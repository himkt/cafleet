use crate::runtime::input::InputGuard;
use crate::runtime::*;
use cafleet_terminal::input::{InputClassifier, InputKind, PasteBoundary, PasteState};
use cafleet_terminal::screen::{ScreenModel, ScreenSnapshot as ModelSnapshot, ScreenView};
use std::collections::VecDeque;
use std::io;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputDrain {
    Pending,
    Quiescent,
}

pub(super) struct DrainedInput {
    instance: Arc<()>,
    turn: u64,
    human_generation: u64,
    pointer_generation: u64,
    output_seq: u64,
    child_output_seq: u64,
    resize_seq: u64,
    health: ObservationHealth,
}

impl DrainedInput {
    pub(super) fn human_generation(&self) -> u64 {
        self.human_generation
    }
    pub(super) fn output_seq(&self) -> u64 {
        self.output_seq
    }

    pub(super) fn observes_child_output_after(&self, boundary: u64) -> bool {
        self.child_output_seq > boundary && self.child_output_seq == self.output_seq
    }

    pub(super) fn resize_seq(&self) -> u64 {
        self.resize_seq
    }

    pub(super) fn observation_gap_count(&self) -> u64 {
        self.health.gap_count
    }
}

pub(crate) enum ProgrammaticWrite {
    Complete { bytes: usize },
    Partial { bytes: usize },
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreviewReadiness {
    Ready,
    Interrupted,
    Changed,
}

pub(crate) trait ByteInput {
    fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize>;
}
pub(crate) trait PtyIo: ByteInput {
    fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize>;
    fn wait_writable(&mut self, deadline: Instant) -> io::Result<()>;
    fn resize(&mut self, size: TerminalSize) -> Result<()>;
    fn close(&mut self) -> Result<()>;
}
pub(crate) trait Display {
    fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize>;
    fn try_flush(&mut self) -> io::Result<()>;
}
pub(crate) trait ScreenObserver {
    fn observe(&mut self, screen: &ScreenSnapshot) -> Result<()>;
    fn observe_step(&mut self, snapshot: impl FnOnce() -> ScreenSnapshot) -> Result<()> {
        self.observe(&snapshot())
    }
    fn input_health(&self) -> ObservationHealth;
    fn parser_failure(&mut self) -> Result<()>;
}
#[derive(Default)]
pub(crate) struct TransportProgress {
    pub(crate) child_eof: bool,
    pub(crate) outer_eof: bool,
    pub(crate) human_bytes: usize,
    pub(crate) forwarded_bytes: usize,
}
pub(crate) struct TransportLimits {
    pub(crate) input_bytes: usize,
    pub(crate) display_bytes: usize,
    pub(crate) bytes_per_tick: usize,
}
pub(crate) struct Transport {
    terminal: TerminalState,
    size: TerminalSize,
    limits: TransportLimits,
    input: VecDeque<u8>,
    display: VecDeque<u8>,
    outer_eof: bool,
    child_eof: bool,
    manual_output_boundary: Option<u64>,
    explicit_literal_boundary: Option<u64>,
    // The marker can revoke chat verification without changing already forwarded submit evidence.
    preview_chat: std::cell::RefCell<Option<(u64, std::sync::Weak<()>)>>,
    forwarded_input_bytes: usize,
    pending_submits: VecDeque<(usize, u64)>,
    verified_manual_submit: Option<(u64, u64)>,
    escape_boundary: Option<u64>,
    manual_queued: bool,
    editor_input_generation: u64,
    human_generation: u64,
    pointer_generation: u64,
    input_classifier: InputClassifier,
    last_prefix_byte: Option<Instant>,
    manual_submit: ManualSubmit,
    input_turn: u64,
    input_instance: Arc<()>,
    input_drain: Option<DrainedInput>,
    drain_blocker: Option<String>,
    observation_fence: ObservationFence,
    observation_remainder: Option<Vec<u8>>,
    clock: Arc<dyn crate::time::Clock>,
    #[cfg(test)]
    observation_hooks: Option<std::sync::Arc<dyn ObservationHooks>>,
    #[cfg(test)]
    observation_phase: ObservationPhase,
    deferred_child_bytes: Option<Vec<u8>>,
    preview_turn: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObservationFence {
    Intact,
    DiscardedOutput,
    ParserFailed,
}

enum AvailableRead {
    Skipped,
    WouldBlock,
    Interrupted,
    Eof,
    Data(Vec<u8>),
}
impl AvailableRead {
    fn available(self) -> Option<Vec<u8>> {
        match self {
            Self::Data(bytes) => Some(bytes),
            Self::Eof => Some(Vec::new()),
            Self::Skipped | Self::WouldBlock | Self::Interrupted => None,
        }
    }
}
fn read_classified(input: &mut impl ByteInput, capacity: usize) -> io::Result<AvailableRead> {
    if capacity == 0 {
        return Ok(AvailableRead::Skipped);
    }
    let mut bytes = vec![0; capacity.min(16384)];
    match input.try_read(&mut bytes) {
        Ok(count) => {
            assert!(count <= bytes.len(), "reader respects supplied capacity");
            bytes.truncate(count);
            Ok(if count == 0 {
                AvailableRead::Eof
            } else {
                AvailableRead::Data(bytes)
            })
        }
        Err(cause) if cause.kind() == ErrorKind::WouldBlock => Ok(AvailableRead::WouldBlock),
        Err(cause) if cause.kind() == ErrorKind::Interrupted => Ok(AvailableRead::Interrupted),
        Err(cause) => Err(cause),
    }
}
fn read_available(input: &mut impl ByteInput, capacity: usize) -> io::Result<Option<Vec<u8>>> {
    read_classified(input, capacity).map(AvailableRead::available)
}
fn write_pending(
    queue: &mut VecDeque<u8>,
    limit: usize,
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
) -> Result<usize> {
    if queue.is_empty() {
        return Ok(0);
    }
    let bytes = queue.make_contiguous();
    let count = match write(&bytes[..bytes.len().min(limit)]) {
        Ok(0) => return Err(error("terminal write made no progress")),
        Ok(count) => count,
        Err(cause) if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => 0,
        Err(cause) => return Err(io_error(cause)),
    };
    ensure(
        count <= bytes.len().min(limit),
        "terminal writer exceeded supplied bytes",
    )?;
    queue.drain(..count);
    Ok(count)
}
impl Transport {
    pub(crate) fn new(
        size: TerminalSize,
        limits: TransportLimits,
        clock: Arc<dyn crate::time::Clock>,
    ) -> Result<Self> {
        ensure(
            limits.input_bytes > 0 && limits.display_bytes > 0 && limits.bytes_per_tick > 0,
            "transport limits must be positive",
        )?;
        Ok(Self {
            terminal: TerminalState::new(size)?,
            size,
            limits,
            input: VecDeque::new(),
            display: VecDeque::new(),
            outer_eof: false,
            child_eof: false,
            manual_output_boundary: None,
            explicit_literal_boundary: None,
            preview_chat: std::cell::RefCell::new(None),
            forwarded_input_bytes: 0,
            pending_submits: VecDeque::new(),
            verified_manual_submit: None,
            escape_boundary: None,
            manual_queued: false,
            editor_input_generation: 0,
            human_generation: 0,
            pointer_generation: 0,
            input_classifier: InputClassifier::default(),
            last_prefix_byte: None,
            manual_submit: ManualSubmit::default(),
            input_turn: 0,
            input_instance: Arc::new(()),
            input_drain: None,
            drain_blocker: None,
            observation_fence: ObservationFence::Intact,
            observation_remainder: None,
            clock,
            #[cfg(test)]
            observation_hooks: None,
            #[cfg(test)]
            observation_phase: ObservationPhase::ChildOutput,
            deferred_child_bytes: None,
            preview_turn: None,
        })
    }
    pub(crate) fn tick(
        &mut self,
        human: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        display: &mut impl Display,
        observer: &mut impl ScreenObserver,
    ) -> Result<TransportProgress> {
        self.invalidate_input_drain();
        let mut progress = TransportProgress {
            human_bytes: self.drain_outer(human)?,
            ..TransportProgress::default()
        };
        progress.forwarded_bytes = self.forward_input(pty, usize::MAX)?;
        if let Some(remainder) = self.observation_remainder.take() {
            self.observe_tick_child(&remainder, observer)?;
        }
        if let Some(bytes) = self.read_child(pty)? {
            self.child_eof = bytes.is_empty();
            self.display.extend(bytes.iter().copied());
            #[cfg(test)]
            if self.observation_fence != ObservationFence::ParserFailed
                && !bytes.is_empty()
                && let Some(hooks) = &self.observation_hooks
                && let Err(cause) =
                    hooks.before(self.observation_phase, ObservationOperation::Parser)
            {
                self.observation_fence = ObservationFence::ParserFailed;
                observer.parser_failure()?;
                return Err(cause);
            }
            if !bytes.is_empty() {
                self.observe_tick_child(&bytes, observer)?;
            }
        }
        self.flush_display(display)?;
        progress.outer_eof = self.outer_eof;
        progress.child_eof = self.child_eof;
        Ok(progress)
    }
    fn observe_tick_child(
        &mut self,
        bytes: &[u8],
        observer: &mut impl ScreenObserver,
    ) -> Result<()> {
        match self.observe_child_bytes(bytes, observer) {
            Ok(()) => Ok(()),
            Err(TerminalObservationError::Parser(cause)) => {
                observer.parser_failure()?;
                Err(cause)
            }
            Err(TerminalObservationError::Observer { cause, .. }) => Err(cause),
        }
    }
    /// An observer failure leaves the unconsumed suffix of `bytes` as the observation
    /// remainder, which the next tick or drain feeds before any new child read; an empty
    /// remainder re-observes the current screen, so observation completes only after a
    /// successful observer callback. A parser failure has no resumable boundary and fences
    /// observation for the transport lifetime.
    fn observe_child_bytes(
        &mut self,
        bytes: &[u8],
        observer: &mut impl ScreenObserver,
    ) -> std::result::Result<(), TerminalObservationError> {
        if self.observation_fence == ObservationFence::ParserFailed {
            return Ok(());
        }
        let observed = if bytes.is_empty() {
            observer
                .observe_step(|| self.terminal.snapshot())
                .map_err(|cause| TerminalObservationError::Observer { cause, consumed: 0 })
        } else {
            self.terminal.feed_observed_classified(bytes, observer)
        };
        match &observed {
            Ok(()) => {}
            Err(TerminalObservationError::Observer { consumed, .. }) => {
                self.retain_observation_remainder(&bytes[*consumed..]);
            }
            Err(TerminalObservationError::Parser(_)) => {
                self.observation_fence = ObservationFence::ParserFailed;
            }
        }
        observed
    }
    fn retain_observation_remainder(&mut self, unobserved: &[u8]) {
        assert!(
            self.observation_remainder.is_none(),
            "an observation remainder is fed before new child output"
        );
        self.observation_remainder = Some(unobserved.to_vec());
    }
    pub(super) fn observation_complete(&self) -> bool {
        self.observation_fence == ObservationFence::Intact && self.observation_remainder.is_none()
    }
    /// One outer-terminal read returns at most the line discipline's buffer, so
    /// a longer terminal reply must reach the child within the same tick: a
    /// child that sees only its first part may parse the rest as keys.
    fn drain_outer(&mut self, human: &mut impl ByteInput) -> Result<usize> {
        self.expire_reply_prefix();
        let mut forwarded = 0;
        while !self.outer_eof {
            let capacity =
                (self.limits.input_bytes - self.input.len()).min(self.limits.bytes_per_tick);
            let Some(bytes) = read_available(human, capacity).map_err(io_error)? else {
                break;
            };
            if bytes.is_empty() {
                self.close_outer();
            } else {
                forwarded += bytes.len();
                self.retain_human(bytes);
            }
        }
        Ok(forwarded)
    }
    fn read_child(&mut self, pty: &mut impl PtyIo) -> Result<Option<Vec<u8>>> {
        if let Some(bytes) = self.deferred_child_bytes.take() {
            return Ok(Some(bytes));
        }
        if self.child_eof {
            return Ok(None);
        }
        read_available(
            pty,
            (self.limits.display_bytes - self.display.len()).min(self.limits.bytes_per_tick),
        )
        .map_err(io_error)
    }
    pub(super) fn drain_exited_child(
        &mut self,
        pty: &mut impl PtyIo,
        display: &mut impl Display,
    ) -> Result<bool> {
        if let Some(bytes) = self.read_child(pty)? {
            self.child_eof = bytes.is_empty();
            self.display.extend(bytes);
        }
        self.flush_display(display)?;
        Ok(self.child_eof && self.display.is_empty())
    }

    #[cfg(test)]
    pub(super) fn prefetch_child_bytes(&mut self, pty: &mut impl PtyIo) -> Result<usize> {
        self.invalidate_input_drain();
        if self.deferred_child_bytes.is_some() {
            return Ok(0);
        }
        if let Some(bytes) = self.read_child(pty)? {
            if bytes.is_empty() {
                self.child_eof = true;
            } else {
                let count = bytes.len();
                self.deferred_child_bytes = Some(bytes);
                return Ok(count);
            }
        }
        Ok(0)
    }
    pub(crate) fn flush_display(&mut self, display: &mut impl Display) -> Result<usize> {
        self.invalidate_input_drain();
        let count = write_pending(&mut self.display, self.limits.bytes_per_tick, |bytes| {
            display.try_write(bytes)
        })?;
        flush_nonblocking(display)?;
        Ok(count)
    }
    pub(crate) fn resize(&mut self, pty: &mut impl PtyIo, size: TerminalSize) -> Result<()> {
        if size == self.size {
            return Ok(());
        }
        self.invalidate_input_drain();
        size.validate()?;
        let sequence = self.terminal.sequence_after(1).inspect_err(|_| {
            self.observation_fence = ObservationFence::ParserFailed;
        })?;
        pty.resize(size)?;
        self.size = size;
        self.terminal.resize_at(size, sequence).inspect_err(|_| {
            self.observation_fence = ObservationFence::ParserFailed;
        })?;
        Ok(())
    }
    pub(super) fn invalidate_input_drain(&mut self) {
        self.input_drain = None;
        self.preview_turn = None;
        self.input_turn = self
            .input_turn
            .checked_add(1)
            .expect("input drain turn fits u64");
    }
    fn forward_input(&mut self, pty: &mut impl PtyIo, limit: usize) -> Result<usize> {
        let ends_in_escape = self.input.back() == Some(&ESC);
        let written = write_pending(&mut self.input, limit, |bytes| pty.try_write(bytes))?;
        if written > 0 {
            self.record_forwarded_submits(written);
            self.escape_boundary =
                (ends_in_escape && self.input.is_empty()).then(|| self.screen_seq());
        }
        if self.manual_queued && self.input.is_empty() {
            self.manual_output_boundary = Some(self.screen_seq());
            self.manual_queued = false;
        }
        Ok(written)
    }

    fn record_forwarded_submits(&mut self, written: usize) {
        self.forwarded_input_bytes = self
            .forwarded_input_bytes
            .checked_add(written)
            .expect("forwarded input byte count fits usize");
        let boundary = self.screen_seq();
        let chat_verified = self.deferred_child_bytes.is_none()
            && self.observation_complete()
            && self
                .preview_chat
                .borrow()
                .as_ref()
                .is_some_and(|(sequence, proof)| {
                    *sequence == boundary && proof.upgrade().is_some()
                });
        while self
            .pending_submits
            .front()
            .is_some_and(|&(end, _)| end <= self.forwarded_input_bytes)
        {
            let (_, submit) = self.pending_submits.pop_front().expect("forwarded submit");
            if chat_verified {
                self.verified_manual_submit = Some((submit, boundary));
            }
        }
    }

    fn retain_human(&mut self, bytes: Vec<u8>) {
        let now = self.clock.now();
        let mut counts = InputCounts::default();
        for (index, &byte) in bytes.iter().enumerate() {
            let update = self.input_classifier.push(byte);
            let paste_started = update.boundary == Some(PasteBoundary::Start);
            let Some(resolved) = update.resolved else {
                continue;
            };
            match resolved.kind {
                InputKind::Manual | InputKind::Paste => counts.human += resolved.bytes.len(),
                InputKind::Pointer { motion_only } => {
                    counts.pointer += resolved.bytes.len();
                    counts.pointer_action |= !motion_only;
                }
                InputKind::Reply => {}
            }
            if resolved.kind == InputKind::Manual && !paste_started {
                let previous = self.manual_submit.generation;
                self.manual_submit.observe(resolved.bytes);
                let submit = self.manual_submit.generation;
                if submit != previous {
                    let end = self
                        .forwarded_input_bytes
                        .checked_add(self.input.len() + index + 1)
                        .expect("submit byte offset fits usize");
                    self.pending_submits.push_back((end, submit));
                }
            } else {
                self.manual_submit.prefix.clear();
            }
        }
        self.last_prefix_byte = self.input_classifier.has_pending_prefix().then_some(now);
        self.manual_queued |= counts.affects_editor();
        self.count_input(counts);
        self.input.extend(bytes);
    }

    fn expire_reply_prefix(&mut self) {
        if self.last_prefix_byte.is_some_and(|last| {
            self.clock.now().saturating_duration_since(last) >= REPLY_PREFIX_BOUND
        }) {
            self.flush_reply_prefix();
        }
    }

    fn flush_reply_prefix(&mut self) {
        self.last_prefix_byte = None;
        let Some(bytes) = self.input_classifier.flush() else {
            return;
        };
        self.manual_submit.observe(bytes);
        let lone_escape = bytes == [ESC];
        let human = bytes.len();
        self.count_input(InputCounts {
            human,
            ..InputCounts::default()
        });
        if lone_escape {
            if self.input.is_empty() {
                self.manual_output_boundary = Some(
                    self.escape_boundary
                        .expect("a forwarded Escape has a screen boundary"),
                );
            } else {
                self.manual_queued = true;
            }
        }
    }

    fn close_outer(&mut self) {
        self.flush_reply_prefix();
        self.outer_eof = true;
    }
    pub(super) fn preview_screen_current(&self) -> bool {
        self.terminal.child_output_seq == self.terminal.sequence
            && self
                .manual_output_boundary
                .is_none_or(|boundary| self.terminal.child_output_seq > boundary)
    }

    pub(super) fn explicit_literal_blocks_preview(
        &mut self,
        verified_empty: bool,
        proof: Option<&DrainedInput>,
    ) -> bool {
        if let Some(boundary) = self.explicit_literal_boundary
            && verified_empty
            && self.preview_screen_current()
            && !self.manual_input_pending()
            && proof.or(self.input_drain.as_ref()).is_some_and(|proof| {
                proof.output_seq() == self.screen_seq()
                    && proof.observes_child_output_after(boundary)
            })
        {
            self.explicit_literal_boundary = None;
        }
        self.explicit_literal_boundary.is_some()
    }
    pub(super) fn resize_generation(&self) -> u64 {
        self.terminal.resize_seq
    }

    fn count_input(&mut self, classified: InputCounts) {
        if classified.affects_editor() {
            self.manual_output_boundary = Some(self.screen_seq());
            self.editor_input_generation = self
                .editor_input_generation
                .checked_add(1)
                .expect("editor input generation fits u64");
        }
        self.human_generation = self
            .human_generation
            .checked_add(u64::try_from(classified.human).expect("human byte count fits u64"))
            .expect("human input generation fits u64");
        self.pointer_generation = self
            .pointer_generation
            .checked_add(u64::try_from(classified.pointer).expect("pointer byte count fits u64"))
            .expect("pointer input generation fits u64");
    }
    pub(super) fn human_generation(&self) -> u64 {
        self.human_generation
    }

    pub(super) fn editor_input_generation(&self) -> u64 {
        self.editor_input_generation
    }

    pub(super) fn set_preview_submit(&mut self, key: &[u8]) {
        assert!(!key.is_empty());
        assert!(self.manual_submit.key.is_empty());
        self.manual_submit.key = key.to_vec();
    }

    pub(super) fn manual_submit_generation(&self) -> u64 {
        self.manual_submit.generation
    }

    pub(super) fn verify_preview_chat(&self, sequence: u64, proof: &Arc<()>) {
        self.preview_chat
            .replace(Some((sequence, Arc::downgrade(proof))));
    }

    pub(super) fn verified_manual_submit(&self) -> Option<(u64, u64)> {
        self.verified_manual_submit
    }

    pub(super) fn manual_input_pending(&self) -> bool {
        // A standalone Escape can close a native menu. Keep matching longer sequences
        // across pauses, but let the editor resume after the child has redrawn.
        let paste = self.input_classifier.paste_state();
        let escape_resolved = paste == PasteState::Opening { matched: 1 }
            && matches!(self.manual_submit.prefix.as_slice(), [] | [ESC])
            && self
                .escape_boundary
                .is_some_and(|seq| self.terminal.child_output_seq > seq);
        self.outer_eof
            || !self.input.is_empty()
            || self.input_classifier.has_pending_prefix()
            || paste == PasteState::Active
            || (!escape_resolved
                && (paste != PasteState::Outside || !self.manual_submit.prefix.is_empty()))
    }

    pub(super) fn pointer_generation(&self) -> u64 {
        self.pointer_generation
    }
    pub(super) fn take_input_drain(&mut self) -> Option<DrainedInput> {
        self.input_drain.take()
    }
    pub(super) fn drain_blocker(&self) -> Option<&str> {
        self.drain_blocker.as_deref()
    }
    pub(super) fn validate_input_drain(
        &self,
        proof: &DrainedInput,
        deadline: Instant,
    ) -> Result<()> {
        self.validate_ordinary(proof, deadline)?;
        ensure(
            proof.health.eligibility == InputEligibility::ComposerEmpty
                && proof.health.visibility == Visibility::NotVisible,
            "input drain is not eligible for composer input",
        )
    }

    pub(super) fn validate_ordinary(&self, proof: &DrainedInput, deadline: Instant) -> Result<()> {
        self.validate_observation_drain(proof, deadline)
    }

    pub(super) fn validate_permission(
        &self,
        proof: &DrainedInput,
        deadline: Instant,
    ) -> Result<()> {
        self.validate_ordinary(proof, deadline)?;
        ensure(
            self.pointer_generation == proof.pointer_generation,
            "input drain pointer binding changed",
        )
    }

    pub(super) fn validate_observation_drain(
        &self,
        proof: &DrainedInput,
        deadline: Instant,
    ) -> Result<()> {
        check_deadline(self.clock.now(), deadline)?;
        ensure(
            Arc::ptr_eq(&self.input_instance, &proof.instance)
                && self.input_turn == proof.turn
                && self.human_generation == proof.human_generation
                && self.screen_seq() == proof.output_seq,
            "input drain binding changed",
        )?;
        ensure(
            self.observation_complete()
                && !self.manual_input_pending()
                && !self.child_eof
                && self.display.len() < self.limits.display_bytes,
            "input transport is no longer quiescent",
        )?;
        proof.health.validate()?;
        ensure(
            !proof.health.degraded
                && proof.health.pending_count == 0
                && proof.health.diagnostic.is_none(),
            "observation drain is not healthy",
        )
    }

    pub(super) fn preview_ready(
        &mut self,
        proof: &DrainedInput,
        outer: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        deadline: Instant,
    ) -> Result<PreviewReadiness> {
        self.preview_turn = None;
        self.validate_permission(proof, deadline)?;
        if self.manual_input_pending() || !self.preview_screen_current() {
            return Ok(PreviewReadiness::Changed);
        }
        let human = read_classified(
            outer,
            self.limits.input_bytes.min(self.limits.bytes_per_tick),
        )
        .map_err(io_error)?;
        if !matches!(human, AvailableRead::WouldBlock) {
            self.invalidate_input_drain();
            match human {
                AvailableRead::Data(bytes) => self.retain_human(bytes),
                AvailableRead::Eof => self.close_outer(),
                AvailableRead::Interrupted => return Ok(PreviewReadiness::Interrupted),
                _ => {}
            }
            return Ok(PreviewReadiness::Changed);
        }
        check_deadline(self.clock.now(), deadline)?;
        let capacity =
            (self.limits.display_bytes - self.display.len()).min(self.limits.bytes_per_tick);
        let child = self.read_drain_child(pty, capacity)?;
        if !matches!(child, AvailableRead::WouldBlock) {
            self.invalidate_input_drain();
            match child {
                AvailableRead::Data(bytes) => self.deferred_child_bytes = Some(bytes),
                AvailableRead::Eof => self.child_eof = true,
                AvailableRead::Interrupted => return Ok(PreviewReadiness::Interrupted),
                _ => {}
            }
            return Ok(PreviewReadiness::Changed);
        }
        check_deadline(self.clock.now(), deadline)?;
        self.preview_turn = Some(proof.turn);
        Ok(PreviewReadiness::Ready)
    }

    pub(super) fn write_preview(
        &mut self,
        proof: &DrainedInput,
        pty: &mut impl PtyIo,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<ProgrammaticWrite> {
        self.validate_permission(proof, deadline)?;
        ensure(
            self.preview_turn == Some(proof.turn)
                && !self.manual_input_pending()
                && !bytes.is_empty(),
            "preview requires a fresh readiness check and nonempty bytes",
        )?;
        self.invalidate_input_drain();
        match pty.try_write(bytes) {
            Ok(0) => Ok(ProgrammaticWrite::Pending),
            result => Self::programmatic_result(result, bytes.len()),
        }
    }

    pub(super) fn write_programmatic(
        &mut self,
        pty: &mut impl PtyIo,
        bytes: &[u8],
        guard: &mut InputGuard<'_>,
        completion_deadline: Instant,
    ) -> Result<ProgrammaticWrite> {
        let write_deadline = guard.begin_write(self, bytes, completion_deadline)?;
        self.invalidate_input_drain();
        check_deadline(self.clock.now(), write_deadline)?;
        guard.mark_io_possible();
        let result = pty.try_write(bytes);
        let may_have_written = match &result {
            Ok(count) => *count > 0,
            Err(cause) => !matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
        };
        if may_have_written && guard.writes_composer_literal() {
            self.explicit_literal_boundary = Some(self.screen_seq());
        }
        let recorded = guard.record_write_result(&result, bytes.len());
        if let Err(recording) = recorded {
            return Err(match result {
                Err(primary) => CafleetError::WithDiagnostics {
                    cause: Box::new(io_error(primary)),
                    diagnostics: vec![recording.message().into_owned()],
                },
                Ok(_) => recording,
            });
        }
        // A write that starts before the literal cutoff may finish during the reserve.
        if !guard.deferred {
            check_deadline(self.clock.now(), completion_deadline)?;
        }
        Self::programmatic_result(result, bytes.len())
    }

    fn programmatic_result(
        result: io::Result<usize>,
        requested: usize,
    ) -> Result<ProgrammaticWrite> {
        match result {
            Ok(count) if count == requested => Ok(ProgrammaticWrite::Complete { bytes: count }),
            Ok(count) if count > requested => {
                Err(error("native input writer exceeded supplied bytes"))
            }
            Ok(0) => Err(error("native input write returned zero bytes")),
            Ok(count) => Ok(ProgrammaticWrite::Partial { bytes: count }),
            Err(cause)
                if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Ok(ProgrammaticWrite::Pending)
            }
            Err(cause) => Err(io_error(cause)),
        }
    }

    pub(crate) fn snapshot(&self) -> ScreenSnapshot {
        self.terminal.snapshot()
    }
    pub(crate) fn screen_seq(&self) -> u64 {
        self.terminal.sequence
    }
    pub(crate) fn bracketed_paste(&self) -> bool {
        self.terminal.model.view().bracketed_paste()
    }
    #[cfg(test)]
    pub(super) fn set_observation_hooks(
        &mut self,
        hooks: std::sync::Arc<dyn ObservationHooks>,
    ) -> Result<()> {
        ensure(
            self.observation_hooks.is_none(),
            "transport observation hooks install once",
        )?;
        self.observation_hooks = Some(hooks);
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn set_observation_phase(&mut self, phase: ObservationPhase) {
        self.observation_phase = phase;
    }
    pub(crate) fn pending_input_bytes(&self) -> usize {
        self.input.len()
    }
    pub(crate) fn pending_display_bytes(&self) -> usize {
        self.display.len()
    }
    pub(crate) fn discard_display_tail(&mut self) -> usize {
        self.invalidate_input_drain();
        if let Some(bytes) = self.deferred_child_bytes.take() {
            if self.observation_fence == ObservationFence::Intact {
                self.observation_fence = ObservationFence::DiscardedOutput;
            }
            self.display.extend(bytes);
        }
        let count = self.display.len();
        self.display.clear();
        count
    }
}

const ROUND_LIMIT: usize = 8;

struct DrainBudget {
    human: usize,
    child: usize,
    manual: usize,
    display: usize,
}

fn unsettled_health(health: &ObservationHealth) -> Option<String> {
    if health.degraded {
        Some(match &health.diagnostic {
            Some(code) => format!("observation degraded: {code}"),
            None => "observation degraded".into(),
        })
    } else if health.pending_count != 0 {
        Some("observation transitions pending".into())
    } else {
        None
    }
}

struct DeadlineObserver<'a, O> {
    inner: &'a mut O,
    deadline: Instant,
    clock: &'a dyn crate::time::Clock,
}
impl<O> DeadlineObserver<'_, O> {
    fn bounded(&mut self, observe: impl FnOnce(&mut O) -> Result<()>) -> Result<()> {
        check_deadline(self.clock.now(), self.deadline)?;
        observe(self.inner)?;
        check_deadline(self.clock.now(), self.deadline)
    }
}
impl<O: ScreenObserver> ScreenObserver for DeadlineObserver<'_, O> {
    fn observe(&mut self, screen: &ScreenSnapshot) -> Result<()> {
        self.bounded(|inner| inner.observe(screen))
    }

    fn observe_step(&mut self, snapshot: impl FnOnce() -> ScreenSnapshot) -> Result<()> {
        self.bounded(|inner| inner.observe_step(snapshot))
    }

    fn input_health(&self) -> ObservationHealth {
        self.inner.input_health()
    }

    fn parser_failure(&mut self) -> Result<()> {
        self.bounded(ScreenObserver::parser_failure)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainInput {
    Forward,
    Retain,
}

impl Transport {
    pub(crate) fn quiesce_for_input(
        &mut self,
        human: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        display: &mut impl Display,
        observer: &mut impl ScreenObserver,
        deadline: Instant,
    ) -> Result<InputDrain> {
        self.quiesce(human, pty, display, observer, deadline, DrainInput::Forward)
    }

    pub(super) fn quiesce_for_preview_continuation(
        &mut self,
        human: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        display: &mut impl Display,
        observer: &mut impl ScreenObserver,
        deadline: Instant,
    ) -> Result<InputDrain> {
        self.quiesce(human, pty, display, observer, deadline, DrainInput::Retain)
    }

    fn quiesce(
        &mut self,
        human: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        display: &mut impl Display,
        observer: &mut impl ScreenObserver,
        deadline: Instant,
        input: DrainInput,
    ) -> Result<InputDrain> {
        self.invalidate_input_drain();
        self.drain_blocker = None;
        check_deadline(self.clock.now(), deadline)?;
        let mut remaining = DrainBudget {
            human: self.limits.bytes_per_tick,
            child: self.limits.bytes_per_tick,
            manual: self.limits.bytes_per_tick,
            display: self.limits.bytes_per_tick,
        };
        for _ in 0..ROUND_LIMIT {
            check_deadline(self.clock.now(), deadline)?;
            self.expire_reply_prefix();
            let human_read = if self.outer_eof {
                AvailableRead::Skipped
            } else {
                read_classified(
                    human,
                    remaining
                        .human
                        .min(self.limits.input_bytes - self.input.len()),
                )
                .map_err(io_error)?
            };
            let human_quiet = matches!(human_read, AvailableRead::WouldBlock);
            let mut interrupted = matches!(human_read, AvailableRead::Interrupted);
            match human_read {
                AvailableRead::Data(bytes) => {
                    remaining.human -= bytes.len();
                    self.retain_human(bytes);
                }
                AvailableRead::Eof => self.close_outer(),
                _ => {}
            }
            check_deadline(self.clock.now(), deadline)?;
            if input == DrainInput::Forward && remaining.manual > 0 && !self.input.is_empty() {
                let written = self.forward_input(pty, remaining.manual)?;
                remaining.manual -= written;
                check_deadline(self.clock.now(), deadline)?;
            }
            if let Some(remainder) = self.observation_remainder.take() {
                remaining.child = remaining
                    .child
                    .checked_sub(remainder.len())
                    .expect("an observation remainder fits a fresh drain's child quota");
                self.observe_drain_child(&remainder, observer, deadline)?;
            }
            let child_read = self.read_drain_child(
                pty,
                remaining
                    .child
                    .min(self.limits.display_bytes - self.display.len()),
            )?;
            let child_quiet = matches!(child_read, AvailableRead::WouldBlock);
            interrupted |= matches!(child_read, AvailableRead::Interrupted);
            match child_read {
                AvailableRead::Data(bytes) => {
                    remaining.child -= bytes.len();
                    self.display.extend(bytes.iter().copied());
                    self.observe_drain_child(&bytes, observer, deadline)?;
                }
                AvailableRead::Eof => self.child_eof = true,
                _ => {}
            }
            check_deadline(self.clock.now(), deadline)?;
            if remaining.display > 0 && !self.display.is_empty() {
                let written = write_pending(&mut self.display, remaining.display, |bytes| {
                    display.try_write(bytes)
                })?;
                remaining.display -= written;
                check_deadline(self.clock.now(), deadline)?;
            }
            flush_nonblocking(display)?;
            check_deadline(self.clock.now(), deadline)?;
            let ended = if interrupted {
                Some("terminal input interrupted")
            } else if self.outer_eof {
                Some("outer terminal closed")
            } else if self.child_eof {
                Some("native output closed")
            } else {
                None
            };
            if let Some(reason) = ended {
                return Ok(self.pending(reason.into()));
            }
            if input == DrainInput::Retain && child_quiet && self.manual_input_pending() {
                return Ok(self.pending("outer input pending".into()));
            }
            if human_quiet
                && child_quiet
                && self.input.is_empty()
                && self.display.len() < self.limits.display_bytes
            {
                if self.input_classifier.has_pending_prefix() {
                    return Ok(self.pending("terminal reply pending".into()));
                }
                if self.manual_input_pending() {
                    return Ok(self.pending("outer input pending".into()));
                }
                if !self.observation_complete() {
                    return Ok(self.pending("observation incomplete".into()));
                }
                let health = observer.input_health();
                check_deadline(self.clock.now(), deadline)?;
                if let Some(reason) = unsettled_health(&health) {
                    return Ok(self.pending(reason));
                }
                let output_seq = self.screen_seq();
                check_deadline(self.clock.now(), deadline)?;
                self.input_drain = Some(DrainedInput {
                    instance: self.input_instance.clone(),
                    turn: self.input_turn,
                    human_generation: self.human_generation,
                    pointer_generation: self.pointer_generation,
                    output_seq,
                    child_output_seq: self.terminal.child_output_seq,
                    resize_seq: self.terminal.resize_seq,
                    health,
                });
                return Ok(InputDrain::Quiescent);
            }
        }
        Ok(self.pending("terminal output still arriving".into()))
    }

    fn pending(&mut self, reason: String) -> InputDrain {
        self.drain_blocker = Some(reason);
        InputDrain::Pending
    }

    fn read_drain_child(&mut self, pty: &mut impl PtyIo, capacity: usize) -> Result<AvailableRead> {
        if capacity == 0 || self.child_eof {
            return Ok(AvailableRead::Skipped);
        }
        if let Some(mut bytes) = self.deferred_child_bytes.take() {
            assert!(!bytes.is_empty(), "prefetch retains positive child bytes");
            let rest = bytes.split_off(bytes.len().min(capacity));
            if !rest.is_empty() {
                self.deferred_child_bytes = Some(rest);
            }
            return Ok(AvailableRead::Data(bytes));
        }
        read_classified(pty, capacity).map_err(io_error)
    }

    fn observe_drain_child(
        &mut self,
        bytes: &[u8],
        observer: &mut impl ScreenObserver,
        deadline: Instant,
    ) -> Result<()> {
        if let Err(cause) = check_deadline(self.clock.now(), deadline) {
            self.retain_observation_remainder(bytes);
            return Err(cause);
        }
        #[cfg(test)]
        if self.observation_fence != ObservationFence::ParserFailed
            && let Some(hooks) = &self.observation_hooks
        {
            if let Err(cause) = hooks.before(self.observation_phase, ObservationOperation::Parser) {
                self.observation_fence = ObservationFence::ParserFailed;
                return Err(cause);
            }
            if let Err(cause) = check_deadline(self.clock.now(), deadline) {
                self.retain_observation_remainder(bytes);
                return Err(cause);
            }
        }
        let clock = self.clock.clone();
        let mut bounded = DeadlineObserver {
            inner: observer,
            deadline,
            clock: clock.as_ref(),
        };
        match self.observe_child_bytes(bytes, &mut bounded) {
            Ok(()) => check_deadline(self.clock.now(), deadline),
            Err(TerminalObservationError::Observer { cause, .. }) => Err(cause),
            Err(TerminalObservationError::Parser(cause)) => match bounded.parser_failure() {
                Ok(()) => Err(cause),
                Err(notification) => Err(CafleetError::WithDiagnostics {
                    cause: Box::new(cause),
                    diagnostics: vec![notification.message().into_owned()],
                }),
            },
        }
    }
}

pub(crate) const REPLY_PREFIX_BOUND: Duration = Duration::from_millis(100);
const ESC: u8 = 0x1b;

fn flush_nonblocking(display: &mut impl Display) -> Result<()> {
    match display.try_flush() {
        Err(cause) if cause.kind() != ErrorKind::WouldBlock => Err(io_error(cause)),
        _ => Ok(()),
    }
}

#[derive(Default)]
struct ManualSubmit {
    key: Vec<u8>,
    prefix: Vec<u8>,
    generation: u64,
}

impl ManualSubmit {
    fn observe(&mut self, bytes: &[u8]) {
        if self.key.is_empty() {
            return;
        }
        let alternatives: &[&[u8]] = if self.key == b"\r" {
            &[b"\x1b[13u", b"\x1b[13;1u", b"\x1b[27;1;13~"]
        } else {
            &[]
        };
        for &byte in bytes {
            self.prefix.push(byte);
            while !self.key.starts_with(&self.prefix)
                && !alternatives.iter().any(|key| key.starts_with(&self.prefix))
            {
                self.prefix.remove(0);
            }
            if self.prefix == self.key || alternatives.contains(&self.prefix.as_slice()) {
                self.generation = self
                    .generation
                    .checked_add(1)
                    .expect("manual submits fit u64");
                self.prefix.clear();
            }
        }
    }
}

#[derive(Default)]
struct InputCounts {
    human: usize,
    pointer: usize,
    pointer_action: bool,
}

impl InputCounts {
    fn affects_editor(&self) -> bool {
        self.human > 0 || self.pointer_action
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScreenSnapshot {
    #[cfg(test)]
    pub(crate) title: String,
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) covered_rows: std::ops::Range<u16>,
    /// The reported viewport width or the widest source row in a cursorless capture.
    pub(crate) painted_cols: u16,
    /// `(row, col)`; `None` for a capture whose source exposes no cursor.
    pub(crate) cursor: Option<(u16, u16)>,
    /// `None` for a capture whose source exposes no screen mode.
    pub(crate) alternate_screen: Option<bool>,
    pub(crate) screen_seq: u64,
    screen: ModelSnapshot,
}

impl ScreenSnapshot {
    pub(crate) fn view(&self) -> ScreenView<'_> {
        self.screen.view()
    }
}

pub(crate) struct TerminalState {
    model: ScreenModel,
    #[cfg(test)]
    title: Arc<std::sync::Mutex<String>>,
    sequence: u64,
    child_output_seq: u64,
    resize_seq: u64,
}
pub(crate) enum TerminalObservationError {
    Parser(CafleetError),
    Observer {
        cause: CafleetError,
        consumed: usize,
    },
}

impl TerminalState {
    pub(crate) fn new(size: TerminalSize) -> Result<Self> {
        size.validate()?;
        #[cfg(test)]
        let (model, title) = {
            let title = Arc::new(std::sync::Mutex::new(String::new()));
            let current_title = Arc::clone(&title);
            let model = ScreenModel::with_title_handler(size.into(), move |bytes| {
                *current_title.lock().expect("title lock is available") =
                    String::from_utf8_lossy(bytes).into_owned();
            });
            (model, title)
        };
        #[cfg(not(test))]
        let model = ScreenModel::new(size.into());
        Ok(Self {
            model: model.map_err(|cause| error(cause.to_string()))?,
            #[cfg(test)]
            title,
            sequence: 0,
            child_output_seq: 0,
            resize_seq: 0,
        })
    }
    fn sequence_after(&self, by: u64) -> Result<u64> {
        self.sequence
            .checked_add(by)
            .ok_or_else(|| error("terminal sequence exhausted"))
    }
    #[cfg(test)]
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Result<()> {
        let sequence = self.sequence_after(bytes.len() as u64)?;
        self.model.feed(bytes);
        if !bytes.is_empty() {
            self.sequence = sequence;
            self.child_output_seq = sequence;
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn feed_observed(
        &mut self,
        bytes: &[u8],
        observer: &mut impl ScreenObserver,
    ) -> Result<()> {
        self.feed_observed_classified(bytes, observer)
            .map_err(|failure| match failure {
                TerminalObservationError::Parser(cause)
                | TerminalObservationError::Observer { cause, .. } => cause,
            })
    }
    pub(crate) fn feed_observed_classified(
        &mut self,
        bytes: &[u8],
        observer: &mut impl ScreenObserver,
    ) -> std::result::Result<(), TerminalObservationError> {
        self.sequence_after(bytes.len() as u64)
            .map_err(TerminalObservationError::Parser)?;
        let start = self.sequence;
        let observed = self.model.feed_observed(bytes, |view, consumed| {
            let sequence = start + consumed as u64;
            self.sequence = sequence;
            self.child_output_seq = sequence;
            match observer.observe_step(|| {
                Self::capture_view(
                    view,
                    sequence,
                    #[cfg(test)]
                    &self.title,
                )
            }) {
                Ok(()) => ControlFlow::Continue(()),
                Err(cause) => ControlFlow::Break(cause),
            }
        });
        match observed {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break((consumed, cause)) => {
                Err(TerminalObservationError::Observer { cause, consumed })
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn resize(&mut self, size: TerminalSize) -> Result<()> {
        size.validate()?;
        self.resize_at(size, self.sequence_after(1)?)
    }

    fn resize_at(&mut self, size: TerminalSize, sequence: u64) -> Result<()> {
        self.model
            .resize(size.into())
            .map_err(|cause| error(cause.to_string()))?;
        self.sequence = sequence;
        self.resize_seq = sequence;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn replay_rows(
        capture: &crate::multiplexer::ScreenCapture,
        covered_rows: std::ops::Range<u16>,
    ) -> Result<ScreenSnapshot> {
        // A herdr layout can be narrower than the PTY that produced the captured rows.
        let painted_cols = if capture.cursor.is_none() {
            capture.widest_row_columns()
        } else {
            capture.cols
        };
        let mut terminal = Self::new(TerminalSize {
            rows: capture.rows,
            cols: capture.cols.max(painted_cols),
        })?;
        let mut bytes = Vec::new();
        if capture.alternate_screen == Some(true) {
            bytes.extend_from_slice(b"\x1b[?1049h");
        }
        let body = capture.body.strip_suffix('\n').unwrap_or(&capture.body);
        for (row, line) in covered_rows.clone().zip(body.split('\n')) {
            bytes.extend_from_slice(format!("\x1b[{};1H", u32::from(row) + 1).as_bytes());
            bytes.extend_from_slice(line.strip_suffix('\r').unwrap_or(line).as_bytes());
            bytes.extend_from_slice(b"\x1b[0m");
        }
        if let Some((row, col)) = capture.cursor {
            bytes.extend_from_slice(
                format!("\x1b[{};{}H", u32::from(row) + 1, u32::from(col) + 1).as_bytes(),
            );
        }
        terminal.feed(&bytes)?;
        Ok(ScreenSnapshot {
            cursor: capture.cursor,
            alternate_screen: capture.alternate_screen,
            painted_cols,
            covered_rows,
            ..terminal.snapshot()
        })
    }

    pub(crate) fn snapshot(&self) -> ScreenSnapshot {
        Self::capture_view(
            self.model.view(),
            self.sequence,
            #[cfg(test)]
            &self.title,
        )
    }

    fn capture_view(
        view: ScreenView<'_>,
        sequence: u64,
        #[cfg(test)] title: &std::sync::Mutex<String>,
    ) -> ScreenSnapshot {
        let TerminalSize { rows, cols } = view.size().into();
        ScreenSnapshot {
            #[cfg(test)]
            title: title.lock().expect("title lock is available").clone(),
            rows,
            cols,
            covered_rows: 0..rows,
            painted_cols: cols,
            cursor: Some(view.cursor_position()),
            alternate_screen: Some(view.alternate_screen()),
            screen_seq: sequence,
            screen: view.snapshot(),
        }
    }
}

impl ByteInput for cafleet_terminal::attached::Input<'_> {
    fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        std::io::Read::read(self, bytes)
    }
}

impl Display for cafleet_terminal::attached::Output<'_> {
    fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        std::io::Write::write(self, bytes)
    }

    fn try_flush(&mut self) -> io::Result<()> {
        std::io::Write::flush(self)
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::test_support::virtual_clock;
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty, Observer};
    use crate::runtime::transport::*;
    use crate::time::Clock as _;
    use crate::time::test_support::TestClock;

    struct Link {
        transport: Transport,
        human: FakeInput,
        pty: FakePty,
        display: FakeDisplay,
        observer: Observer,
        clock: Arc<TestClock>,
        until: Instant,
    }

    impl Link {
        fn new() -> Self {
            let clock = virtual_clock();
            let limits = TransportLimits {
                input_bytes: 64,
                display_bytes: 64,
                bytes_per_tick: 32,
            };
            let size = TerminalSize { rows: 24, cols: 80 };
            Self {
                transport: Transport::new(size, limits, clock.clone()).unwrap(),
                human: FakeInput::default(),
                pty: FakePty::new(b"", 32),
                display: FakeDisplay::default(),
                observer: Observer::default(),
                until: clock.now() + Duration::from_secs(1),
                clock,
            }
        }

        fn tick(&mut self) -> Result<TransportProgress> {
            self.transport.tick(
                &mut self.human,
                &mut self.pty,
                &mut self.display,
                &mut self.observer,
            )
        }

        fn drain(&mut self) -> Result<InputDrain> {
            self.transport.quiesce_for_input(
                &mut self.human,
                &mut self.pty,
                &mut self.display,
                &mut self.observer,
                self.until,
            )
        }

        fn pending(&mut self) {
            assert_eq!(self.drain().unwrap(), InputDrain::Pending);
            assert!(self.transport.take_input_drain().is_none());
        }

        fn proof(&mut self) -> DrainedInput {
            assert_eq!(self.drain().unwrap(), InputDrain::Quiescent);
            let proof = self.transport.take_input_drain().unwrap();
            self.transport
                .validate_permission(&proof, self.until)
                .unwrap();
            proof
        }

        fn ready(&mut self, proof: &DrainedInput) -> PreviewReadiness {
            self.transport
                .preview_ready(proof, &mut self.human, &mut self.pty, self.until)
                .unwrap()
        }

        fn write(&mut self, proof: &DrainedInput, bytes: &[u8]) -> Result<ProgrammaticWrite> {
            self.transport
                .write_preview(proof, &mut self.pty, bytes, self.until)
        }
    }

    #[test]
    fn narrow_resize_requires_fresh_output_and_duplicate_preserves_submit_evidence() {
        let mut link = Link::new();
        let narrow = TerminalSize { rows: 1, cols: 1 };
        link.transport.resize(&mut link.pty, narrow).unwrap();
        assert!(!link.transport.preview_screen_current());
        let screen = link.transport.snapshot();
        assert_eq!((screen.rows, screen.cols), (1, 2));
        assert_eq!(link.proof().resize_seq(), 1);

        let bytes = "界".as_bytes();
        link.pty.output.chunks.push_back(bytes[..1].to_vec());
        let mut partial = link.proof();
        assert_eq!(partial.output_seq(), 2);
        link.pty.output.chunks.push_back(bytes[1..].to_vec());
        let current = link.proof();
        assert_eq!(current.output_seq(), 4);
        partial.turn = current.turn;
        let transport = &mut link.transport;
        assert!(transport.validate_ordinary(&partial, link.until).is_err());
        let chat = Arc::new(());
        transport.set_preview_submit(b"\r");
        transport.verify_preview_chat(4, &chat);
        transport.resize(&mut link.pty, narrow).unwrap();
        transport.validate_permission(&current, link.until).unwrap();
        assert!(transport.preview_screen_current());
        assert_eq!(link.pty.sizes, [narrow]);
        link.human.chunks.push_back(b"\r".to_vec());
        link.tick().unwrap();
        assert_eq!(link.transport.verified_manual_submit(), Some((1, 4)));
        assert!(!link.transport.preview_screen_current());
    }

    #[test]
    fn failed_resize_invalidates_the_turn_without_changing_the_screen() {
        let mut link = Link::new();
        let proof = link.proof();
        link.pty.fail_resize = true;
        let size = TerminalSize { rows: 20, cols: 60 };
        assert!(link.transport.resize(&mut link.pty, size).is_err());
        assert_eq!(link.transport.screen_seq(), proof.output_seq());
        assert!(
            link.transport
                .validate_ordinary(&proof, link.until)
                .is_err()
        );
        assert_eq!(link.proof().resize_seq(), 0);
    }

    #[test]
    fn late_input_or_interruption_revokes_preview_authority_and_preserves_bytes() {
        let mut link = Link::new();
        let proof = link.proof();
        link.human.chunks.push_back(b"x".to_vec());
        assert_eq!(link.ready(&proof), PreviewReadiness::Changed);
        assert!(link.write(&proof, b"!").is_err());
        link.pty.output.chunks.push_back(b"echo".to_vec());
        let proof = link.proof();
        assert_eq!(link.pty.written, b"x");
        link.pty.output.interruptions = 1;
        assert_eq!(link.ready(&proof), PreviewReadiness::Interrupted);
        assert!(link.write(&proof, b"!").is_err());
        let proof = link.proof();
        link.pty.output.chunks.push_back(b"dialog".to_vec());
        assert_eq!(link.ready(&proof), PreviewReadiness::Changed);
        assert!(link.write(&proof, b"!").is_err());
        link.pty.output.interruptions = 1;
        link.pending();
        assert_eq!(link.display.bytes, b"echodialog");
        link.proof();
        assert_eq!(link.pty.written, b"x");
        assert_eq!(link.display.bytes, b"echodialog");
    }

    #[test]
    fn preview_authority_is_consumed_even_for_partial_or_blocked_writes() {
        let mut link = Link::new();
        let bytes = "界".as_bytes();
        let proof = link.proof();
        assert!(link.write(&proof, bytes).is_err());
        assert_eq!(link.ready(&proof), PreviewReadiness::Ready);
        link.pty.max_write = 1;
        assert!(matches!(
            link.write(&proof, bytes),
            Ok(ProgrammaticWrite::Partial { bytes: 1 })
        ));
        assert!(link.write(&proof, &bytes[1..]).is_err());

        link.pty.blocked = true;
        let proof = link.proof();
        assert_eq!(link.ready(&proof), PreviewReadiness::Ready);
        assert!(matches!(
            link.write(&proof, &bytes[1..]),
            Ok(ProgrammaticWrite::Pending)
        ));
        link.pty.blocked = false;
        link.pty.max_write = 2;
        assert!(link.write(&proof, &bytes[1..]).is_err());
        let proof = link.proof();
        assert_eq!(link.ready(&proof), PreviewReadiness::Ready);
        assert!(matches!(
            link.write(&proof, &bytes[1..]),
            Ok(ProgrammaticWrite::Complete { bytes: 2 })
        ));
        assert!(link.write(&proof, bytes).is_err());
        assert_eq!(link.pty.written, bytes);
    }

    #[test]
    fn continuation_observes_redraw_before_forwarding_retained_keys() {
        let mut link = Link::new();
        link.human = FakeInput::new(b"manual\r", 3);
        link.pty.output = FakeInput::new(b"redraw", 2);
        let result = link.transport.quiesce_for_preview_continuation(
            &mut link.human,
            &mut link.pty,
            &mut link.display,
            &mut link.observer,
            link.until,
        );
        assert_eq!(result.unwrap(), InputDrain::Pending);
        assert!(link.transport.take_input_drain().is_none());
        assert!(link.pty.offers.is_empty());
        assert_eq!(link.transport.snapshot().view().contents(), "redraw");
        assert_eq!(link.proof().human_generation(), 7);
        assert_eq!(link.pty.written, b"manual\r");
        assert_eq!(link.display.bytes, b"redraw");
    }

    #[test]
    fn exited_child_drain_preserves_pending_keys_and_flushes_output_after_eof() {
        let mut link = Link::new();
        link.transport.retain_human(b"late keys".to_vec());
        link.pty.output.chunks.push_back(b"final output".to_vec());
        link.pty.output.chunks.push_back(Vec::new());
        link.display.blocked = true;
        for _ in 0..2 {
            assert!(
                !link
                    .transport
                    .drain_exited_child(&mut link.pty, &mut link.display)
                    .unwrap()
            );
        }
        link.display.blocked = false;
        assert!(
            link.transport
                .drain_exited_child(&mut link.pty, &mut link.display)
                .unwrap()
        );
        assert_eq!(link.display.bytes, b"final output");
        assert!(link.pty.written.is_empty());
        assert_eq!(link.transport.pending_input_bytes(), b"late keys".len());
    }

    #[test]
    fn ordinary_drain_waits_for_manual_paste_across_prefix_expiry() {
        let mut link = Link::new();
        let stale = link.proof();

        for (part, forwarded) in [
            (b"\x1b[".as_slice(), b"\x1b[".as_slice()),
            (b"200~draft", b"\x1b[200~draft"),
            (b"\x1b[20", b"\x1b[200~draft\x1b[20"),
        ] {
            link.human.chunks.push_back(part.to_vec());
            link.pending();
            assert_eq!(link.pty.written, forwarded);
            link.clock.advance(REPLY_PREFIX_BOUND);
            link.pending();
            assert_eq!(link.pty.written, forwarded);
        }

        assert!(
            link.transport
                .validate_ordinary(&stale, link.until)
                .is_err()
        );
        link.human.chunks.push_back(b"1~".to_vec());
        link.proof();
        assert_eq!(link.pty.written, b"\x1b[200~draft\x1b[201~");
    }

    #[test]
    fn ordinary_proof_requires_a_closed_paste_even_with_current_bindings() {
        let mut link = Link::new();
        let proof = link.proof();
        for byte in b"\x1b[200~draft" {
            link.transport.input_classifier.push(*byte);
        }
        assert!(link.transport.manual_input_pending());
        assert!(
            link.transport
                .validate_ordinary(&proof, link.until)
                .is_err()
        );
    }

    #[test]
    fn paste_across_prefix_expiry_attributes_submit_to_the_last_written_byte() {
        let mut link = Link::new();
        link.transport.set_preview_submit(b"\r");
        let proof = Arc::new(());
        let screen = link.transport.screen_seq();
        link.transport.verify_preview_chat(screen, &proof);

        link.human = FakeInput::new(b"\x1b[", 16);
        link.tick().unwrap();
        assert_eq!(link.pty.written, b"\x1b[");
        assert_eq!(link.transport.human_generation(), 0);
        assert_eq!(link.transport.editor_input_generation(), 0);
        assert!(link.transport.manual_input_pending());

        link.clock
            .advance(REPLY_PREFIX_BOUND - Duration::from_millis(1));
        link.tick().unwrap();
        assert_eq!(link.transport.human_generation(), 0);

        link.clock.advance(Duration::from_millis(1));
        link.tick().unwrap();
        assert_eq!(link.transport.human_generation(), 2);
        assert_eq!(link.transport.editor_input_generation(), 1);
        assert_eq!(link.transport.verified_manual_submit(), None);

        let remainder = b"200~\r\x1b[I\x1b[201~\r";
        link.pty.max_write = remainder.len() - 1;
        link.human.chunks.push_back(remainder.to_vec());
        link.tick().unwrap();
        assert_eq!(
            link.transport.human_generation(),
            2 + remainder.len() as u64
        );
        assert_eq!(link.transport.pointer_generation(), 0);
        assert_eq!(link.transport.editor_input_generation(), 2);
        assert_eq!(link.transport.manual_submit_generation(), 1);
        assert_eq!(link.transport.pending_input_bytes(), 1);
        assert_eq!(link.transport.verified_manual_submit(), None);

        link.tick().unwrap();
        assert_eq!(
            link.pty.written,
            [b"\x1b[".as_slice(), remainder.as_slice()].concat()
        );
        assert_eq!(link.transport.pending_input_bytes(), 0);
        assert_eq!(link.transport.verified_manual_submit(), Some((1, screen)));
        assert_eq!(link.transport.editor_input_generation(), 2);
    }

    #[test]
    fn submit_matching_survives_prefix_expiry() {
        let mut link = Link::new();
        link.transport.set_preview_submit(b"\r");
        link.human = FakeInput::new(b"\x1b[13;", 5);
        link.tick().unwrap();
        link.clock.advance(REPLY_PREFIX_BOUND);
        link.tick().unwrap();
        assert!(link.transport.manual_input_pending());
        link.human.chunks.push_back(b"1u".to_vec());
        link.tick().unwrap();
        assert_eq!(link.transport.manual_submit_generation(), 1);
        assert!(!link.transport.manual_input_pending());
    }

    #[test]
    fn split_reply_and_pointer_reports_are_forwarded_before_classification() {
        let cases = [
            ("reply", b"\x1b[24;".as_slice(), b"80R".as_slice(), 0),
            ("X10", b"\x1b[M\xff", b"\x80\x7f", 6),
        ];
        for (name, prefix, suffix, pointers) in cases {
            let mut link = Link::new();
            link.human.chunks.push_back(prefix.to_vec());
            link.pending();
            assert_eq!(link.pty.written, prefix, "{name}");
            assert_eq!(link.transport.pointer_generation(), 0, "{name}");
            assert_eq!(link.transport.human_generation(), 0, "{name}");
            link.human.chunks.push_back(suffix.to_vec());
            let proof = link.proof();
            assert_eq!(link.pty.written, [prefix, suffix].concat(), "{name}");
            assert_eq!(proof.pointer_generation, pointers, "{name}");
            assert_eq!(proof.human_generation(), 0, "{name}");
        }
    }

    #[test]
    fn mixed_burst_is_offered_once_and_only_permission_binds_pointer_activity() {
        let mut link = Link::new();
        let bytes = b"x\x1b[24;80R\x1b[M\xff\x80\x7fy";
        link.human = FakeInput::new(bytes, 3);
        let progress = link.tick().unwrap();
        assert_eq!(progress.human_bytes, bytes.len());
        assert_eq!(progress.forwarded_bytes, bytes.len());
        assert_eq!(link.pty.offers, [bytes.to_vec()]);
        assert_eq!(link.pty.written, bytes);
        let mut proof = link.proof();
        assert_eq!(proof.human_generation(), 2);
        assert_eq!(proof.pointer_generation, 6);
        let transport = &link.transport;
        assert!(
            transport
                .validate_permission(&proof, link.clock.now())
                .is_err()
        );
        proof.pointer_generation = 0;
        transport.validate_ordinary(&proof, link.until).unwrap();
        assert!(transport.validate_permission(&proof, link.until).is_err());
        proof.pointer_generation = 6;
        proof.human_generation = 0;
        assert!(transport.validate_ordinary(&proof, link.until).is_err());
        assert!(transport.validate_permission(&proof, link.until).is_err());
    }

    #[test]
    fn outer_eof_counts_the_forwarded_prefix_as_manual_and_prevents_proof() {
        let mut link = Link::new();
        link.human = FakeInput::new(b"ab\x1b[", 2);
        link.human.eof = true;
        let progress = link.tick().unwrap();
        assert!(progress.outer_eof && !progress.child_eof);
        assert_eq!(link.pty.written, b"ab\x1b[");
        assert_eq!(link.transport.human_generation(), 4);
        link.pending();
    }

    #[test]
    fn drain_needs_a_quiet_round_within_both_byte_budgets() {
        let cases = [("rounds", 1, 8), ("bytes", 32, 32)];
        for (name, width, limit) in cases {
            let mut link = Link::new();
            link.human = FakeInput::new(&vec![b'h'; limit + 1], width);
            link.pty.output = FakeInput::new(&vec![b'c'; limit + 1], width);
            link.pending();
            assert_eq!(link.pty.written, vec![b'h'; limit], "{name}");
            assert_eq!(link.display.bytes, vec![b'c'; limit], "{name}");
            assert_eq!(link.proof().output_seq(), limit as u64 + 1, "{name}");
            assert_eq!(link.pty.written, vec![b'h'; limit + 1], "{name}");
        }
    }

    #[test]
    fn bounded_queues_resume_in_order_through_partial_writes_before_child_eof() {
        let mut link = Link::new();
        link.transport.limits.input_bytes = 4;
        link.transport.limits.display_bytes = 4;
        let keys = "a界b".as_bytes();
        let child = "界ab".as_bytes();
        link.human = FakeInput::new(keys, 2);
        link.pty.output = FakeInput::new(child, 2);
        link.pty.blocked = true;
        link.display.blocked = true;
        link.pending();
        assert_eq!(link.human.consumed, keys[..4]);
        assert_eq!(link.pty.output.consumed, child[..4]);
        assert_eq!(link.transport.pending_display_bytes(), 4);
        assert_eq!(link.transport.pending_input_bytes(), 4);
        link.pty.blocked = false;
        link.pty.max_write = 1;
        link.pending();
        assert_eq!(link.pty.written, keys);
        link.display.blocked = false;
        link.display.max_write = Some(1);
        assert_eq!(link.proof().output_seq(), 5);
        while link.transport.pending_display_bytes() > 0 {
            assert_eq!(link.transport.flush_display(&mut link.display).unwrap(), 1);
        }
        assert_eq!(link.display.bytes, child);
        link.pty.output.eof = true;
        let progress = link.tick().unwrap();
        assert!(progress.child_eof && !progress.outer_eof);
        link.pending();
    }

    #[test]
    fn expiry_preserves_completed_reads_and_stops_later_io_until_a_fresh_drain() {
        let mut link = Link::new();
        link.human = FakeInput::new(b"key", 3);
        link.pty.output = FakeInput::new(b"oldnew", 3);
        let clock = link.clock.clone();
        link.human.after_read = Some(Box::new(move || clock.advance(Duration::from_secs(1))));
        assert!(matches!(link.drain(), Err(CafleetError::DeadlineExceeded)));
        assert!(link.transport.take_input_drain().is_none());
        assert_eq!(link.transport.human_generation(), 3);
        assert!(link.pty.written.is_empty());
        assert!(link.pty.output.consumed.is_empty());

        link.until += Duration::from_secs(1);
        let clock = link.clock.clone();
        link.pty.output.after_read = Some(Box::new(move || clock.advance(Duration::from_secs(1))));
        assert!(matches!(link.drain(), Err(CafleetError::DeadlineExceeded)));
        assert!(link.transport.take_input_drain().is_none());
        assert_eq!(link.pty.written, b"key");
        assert_eq!(link.pty.output.consumed, b"old");
        assert!(link.observer.screens.is_empty());
        assert!(link.display.bytes.is_empty());
        link.until += Duration::from_secs(1);
        assert_eq!(link.proof().output_seq(), 6);
        assert_eq!(
            link.observer.screens,
            [(3, "old".into()), (6, "oldnew".into())]
        );
        assert_eq!(link.display.bytes, b"oldnew");
    }

    #[test]
    fn interrupted_observation_resumes_the_suffix_or_final_snapshot_before_display() {
        let cases = [("suffix", "a\rb", "b"), ("snapshot", "a", "a")];
        for (name, bytes, resumed) in cases {
            let mut link = Link::new();
            link.pty.output.chunks.push_back(bytes.as_bytes().to_vec());
            link.observer.fail = true;
            assert!(link.drain().is_err(), "{name}");
            assert!(!link.transport.observation_complete(), "{name}");
            assert!(link.transport.take_input_drain().is_none(), "{name}");
            assert!(link.display.bytes.is_empty(), "{name}");
            link.observer.fail = false;
            link.observer.screens.clear();
            link.pty.output.chunks.push_back(b"!".to_vec());
            link.tick().unwrap();
            let last = bytes.len() as u64;
            let screens = &link.observer.screens;
            assert_eq!(
                screens[screens.len() - 2],
                (last, resumed.to_owned()),
                "{name}"
            );
            assert_eq!(screens.last().unwrap().1, format!("{resumed}!"), "{name}");
            assert_eq!(link.proof().output_seq(), last + 1, "{name}");
            assert_eq!(link.display.bytes, format!("{bytes}!").as_bytes(), "{name}");
        }
    }

    #[test]
    fn sequence_exhaustion_fences_the_entire_read_and_future_proofs() {
        let mut link = Link::new();
        link.transport.terminal.sequence = u64::MAX - 2;
        link.pty.output = FakeInput::new(b"a\rb", 3);
        assert!(
            matches!(link.tick(), Err(e) if e.message().contains("terminal sequence exhausted"))
        );
        assert!(link.observer.parser_failed);
        link.pty.output.chunks.push_back(b"x".to_vec());
        link.pending();
        assert!(link.observer.screens.is_empty());
        assert_eq!(link.transport.screen_seq(), u64::MAX - 2);
        assert_eq!(link.display.bytes, b"a\rbx");
        link.pending();
    }

    #[test]
    fn discarding_unobserved_prefetch_permanently_fences_proofs() {
        let mut link = Link::new();
        link.pty.output = FakeInput::new(b"lostnext", 4);
        assert_eq!(
            link.transport.prefetch_child_bytes(&mut link.pty).unwrap(),
            4
        );
        assert_eq!(link.transport.discard_display_tail(), 4);
        link.pending();
        assert_eq!(link.display.bytes, b"next");
        assert_eq!(link.transport.screen_seq(), 4);
        link.pending();
    }

    #[test]
    fn only_persisted_healthy_observations_allow_a_fresh_proof() {
        use crate::runtime::observation::test_support::controller::fixture_clock;
        use crate::runtime::writer::test_support::*;

        let mut link = Link::new();
        let fixture = WriterFixture::new();
        let mut controller = ObservationController::new(&fixture.fixture.run, None).unwrap();
        let clock = fixture_clock();
        let hooks = Arc::new(Hooks::default());
        let mut writer = start(&fixture, hooks.clone());
        let release = Release(hooks.clone());
        hooks.pause(WriterBoundary::Persist);
        writer.submit(transition(&fixture, 1)).unwrap();
        hooks.wait(WriterBoundary::Persist, 1);
        let drain = |link: &mut Link, controller: &mut ObservationController| {
            link.transport
                .quiesce_for_input(
                    &mut link.human,
                    &mut link.pty,
                    &mut link.display,
                    &mut controller.observer(&writer, &clock),
                    link.until,
                )
                .unwrap()
        };
        assert_eq!(writer.status().pending_count, 1);
        assert_eq!(drain(&mut link, &mut controller), InputDrain::Pending);
        assert!(link.transport.take_input_drain().is_none());
        drop(release);
        yield_until(|| writer.status().pending_count == 0);
        assert_eq!(committed(&fixture), 1);
        assert_eq!(drain(&mut link, &mut controller), InputDrain::Quiescent);
        let proof = link.transport.take_input_drain().unwrap();
        link.transport
            .validate_ordinary(&proof, link.until)
            .unwrap();
        assert!(
            link.transport
                .validate_input_drain(&proof, link.until)
                .is_err()
        );
        controller
            .observer_failed(ObservationFailure::Parser, &clock)
            .unwrap();
        assert!(controller.health(&writer).degraded);
        assert_eq!(drain(&mut link, &mut controller), InputDrain::Pending);
        assert!(link.transport.take_input_drain().is_none());
        assert_eq!(writer.finish(deadline()), (0, 0));
        assert!(writer.joined());
    }

    mod spec_terminal_vectors {
        use crate::runtime::TerminalSize;
        use crate::runtime::transport::test_support::Observer;
        use crate::runtime::transport::*;
        use cafleet_terminal::screen::Color;
        use serde_json::Value;
        use serde_json::json;
        use std::collections::BTreeSet;

        const VECTOR_PATH: &str = "spec/terminal-vectors.json";
        const VECTOR_JSON: &str = include_str!("../../spec/terminal-vectors.json");

        fn spec_vectors() -> Vec<Value> {
            let vectors: Vec<Value> = serde_json::from_str(VECTOR_JSON)
                .unwrap_or_else(|error| panic!("{VECTOR_PATH}: {error}"));
            assert!(
                !vectors.is_empty(),
                "{VECTOR_PATH}: expected a nonempty array"
            );
            vectors
        }

        fn object_keys(value: &Value, id: &str, required: &[&str], optional: &[&str]) {
            let object = value
                .as_object()
                .unwrap_or_else(|| panic!("{id}: object expected: {value}"));
            for key in required {
                assert!(
                    object.contains_key(*key),
                    "{id}: {key} is required: {value}"
                );
            }
            for key in object.keys() {
                assert!(
                    required.contains(&key.as_str()) || optional.contains(&key.as_str()),
                    "{id}: unknown key {key}: {value}"
                );
            }
        }

        fn size(rows: &Value, cols: &Value, id: &str) -> TerminalSize {
            let dimension = |value: &Value| {
                value
                    .as_u64()
                    .filter(|value| *value > 0)
                    .and_then(|value| u16::try_from(value).ok())
                    .unwrap_or_else(|| panic!("{id}: positive dimension expected: {value}"))
            };
            TerminalSize {
                rows: dimension(rows),
                cols: dimension(cols),
            }
        }

        fn hex_bytes(hex: &str, id: &str) -> Vec<u8> {
            assert!(
                hex.len().is_multiple_of(2)
                    && hex
                        .chars()
                        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{id}: feed_hex is lowercase hex: {hex}"
            );
            (0..hex.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect()
        }

        fn row_text(screen: &ScreenSnapshot, row: u16, id: &str) -> String {
            crate::coding_agent::detector::row_cells(screen, row, screen.cols)
                .unwrap_or_else(|error| panic!("{id}: row {row}: {error}"))
                .into_iter()
                .map(|cell| cell.text)
                .collect()
        }

        fn colour(colour: Color) -> Value {
            match colour {
                Color::Default => json!("default"),
                Color::Indexed(index) => json!({"kind":"indexed","index":index}),
                Color::Rgb(r, g, b) => json!({"kind":"rgb","r":r,"g":g,"b":b}),
            }
        }

        fn assert_cell(screen: &ScreenSnapshot, expected: &Value, id: &str) {
            object_keys(
                expected,
                id,
                &["row", "col"],
                &["contents", "wide", "continuation", "fg", "bg", "faint"],
            );
            let coordinate = |field| {
                expected[field]
                    .as_u64()
                    .and_then(|value| u16::try_from(value).ok())
                    .unwrap_or_else(|| {
                        panic!("{id}: cell {field} must be a u16: {}", expected[field])
                    })
            };
            let row = coordinate("row");
            let col = coordinate("col");
            let cell = screen
                .view()
                .cell(row, col)
                .unwrap_or_else(|| panic!("{id}: cell ({row},{col}) is inside the screen"));
            let actual = json!({
                "contents": cell.contents(),
                "wide": cell.is_wide(),
                "continuation": cell.is_wide_continuation(),
                "fg": colour(cell.fgcolor()),
                "bg": colour(cell.bgcolor()),
                "faint": cell.dim(),
            });
            for (key, value) in expected.as_object().unwrap() {
                if key == "row" || key == "col" {
                    continue;
                }
                assert_eq!(&actual[key], value, "{id}: cell ({row},{col}) {key}");
            }
        }

        fn run_vector(vector: &Value, id: &str) {
            object_keys(
                vector,
                id,
                &["id", "rows", "cols", "steps", "expect"],
                &["observations"],
            );
            let mut terminal = TerminalState::new(size(&vector["rows"], &vector["cols"], id))
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            let mut observer = Observer::default();
            let steps = vector["steps"]
                .as_array()
                .unwrap_or_else(|| panic!("{id}: steps is an array"));
            assert!(!steps.is_empty(), "{id}: steps is non-empty");
            for (index, step) in steps.iter().enumerate() {
                let context = format!("{id}: step {}", index + 1);
                let step_object = step
                    .as_object()
                    .unwrap_or_else(|| panic!("{context}: object expected: {step}"));
                assert_eq!(
                    step_object.len(),
                    1,
                    "{context}: one action per step: {step}"
                );
                if let Some(hex) = step.get("feed_hex") {
                    let hex = hex
                        .as_str()
                        .unwrap_or_else(|| panic!("{context}: feed_hex is a string: {step}"));
                    let bytes = hex_bytes(hex, &context);
                    terminal
                        .feed_observed(&bytes, &mut observer)
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                } else if let Some(resize) = step.get("resize") {
                    let Some([rows, cols]) = resize.as_array().map(Vec::as_slice) else {
                        panic!("{context}: resize is [ROWS, COLS]: {step}")
                    };
                    terminal
                        .resize(size(rows, cols, &context))
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                } else {
                    panic!("{context}: a step is feed_hex or resize: {step}");
                }
            }
            if let Some(observations) = vector.get("observations") {
                let seen = observer
                    .screens
                    .iter()
                    .map(|(sequence, _)| json!(sequence))
                    .collect::<Vec<_>>();
                assert_eq!(&json!(seen), observations, "{id}: observations");
            }
            let expect = &vector["expect"];
            object_keys(
                expect,
                id,
                &[],
                &[
                    "lines",
                    "wrapped",
                    "cursor",
                    "alternate_screen",
                    "bracketed_paste",
                    "screen_seq",
                    "cells",
                ],
            );
            let screen = terminal.snapshot();
            let actual = json!({
                "lines": (0..screen.rows).map(|row| row_text(&screen, row, id)).collect::<Vec<_>>(),
                "wrapped": (0..screen.rows).filter(|row| screen.view().row_wrapped(*row)).collect::<Vec<_>>(),
                "cursor": screen.cursor.map(|(row, col)| json!([row, col])),
                "alternate_screen": screen.alternate_screen,
                "bracketed_paste": screen.view().bracketed_paste(),
                "screen_seq": screen.screen_seq,
            });
            for (key, value) in expect.as_object().unwrap() {
                if key == "cells" {
                    let cells = value
                        .as_array()
                        .unwrap_or_else(|| panic!("{id}: cells is an array: {value}"));
                    for cell in cells {
                        assert_cell(&screen, cell, id);
                    }
                } else {
                    assert_eq!(&actual[key], value, "{id}: {key}");
                }
            }
        }

        #[test]
        fn printable_scalars_advance_by_the_library_width_capped_at_two_cells() {
            use unicode_width::UnicodeWidthChar;

            let mut terminal = TerminalState::new(TerminalSize { rows: 1, cols: 3 }).unwrap();
            for glyph in char::MIN..=char::MAX {
                if glyph.is_control() || glyph == char::REPLACEMENT_CHARACTER {
                    continue;
                }
                let width = glyph.width().expect("printable scalar has a width").min(2);
                terminal.feed(b"\r").unwrap();
                terminal
                    .feed(glyph.encode_utf8(&mut [0; 4]).as_bytes())
                    .unwrap();
                let (_, col) = terminal.model.view().cursor_position();
                assert_eq!(usize::from(col), width, "{glyph:?}");
            }
        }

        #[test]
        fn the_screen_model_meets_every_terminal_conformance_vector_of_the_specification() {
            let vectors = spec_vectors();
            let mut ids = BTreeSet::new();
            let mut replayed = Vec::with_capacity(vectors.len());
            for (index, vector) in vectors.iter().enumerate() {
                let id = vector["id"].as_str().unwrap_or_else(|| {
                    panic!(
                        "{VECTOR_PATH}: vector {} needs a string ID: {vector}",
                        index + 1
                    )
                });
                assert!(ids.insert(id), "{VECTOR_PATH}: duplicate vector ID {id}");
                run_vector(vector, id);
                replayed.push(id);
            }
            if let Some(destination) = std::env::var_os("CAFLEET_TERMINAL_VECTOR_IDS") {
                std::fs::write(destination, serde_json::to_vec(&replayed).unwrap())
                    .expect("write replayed terminal vector IDs");
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io;
    use std::io::ErrorKind;
    use std::rc::Rc;

    use crate::runtime::transport::*;
    #[derive(Default)]
    pub(crate) struct Observer {
        pub(crate) screens: Vec<(u64, String)>,
        pub(crate) fail: bool,
        pub(crate) parser_failed: bool,
    }

    impl ScreenObserver for Observer {
        fn input_health(&self) -> ObservationHealth {
            ObservationHealth {
                visibility: Visibility::NotVisible,
                eligibility: InputEligibility::ComposerEmpty,
                pending_count: 0,
                gap_count: 0,
                degraded: false,
                diagnostic: None,
                writer_diagnostic: None,
                gap_open_since: None,
                geometry: None,
            }
        }

        fn parser_failure(&mut self) -> Result<()> {
            self.parser_failed = true;
            Ok(())
        }

        fn observe(&mut self, screen: &ScreenSnapshot) -> Result<()> {
            self.screens
                .push((screen.screen_seq, screen.view().contents()));
            ensure(!self.fail, "fixture observation queue unavailable")
        }
    }

    /// Terminal input that first fails `interruptions` reads with `EINTR`, then yields its
    /// queued chunks one per read, then `WouldBlock`, or end of file once `eof` is set.
    #[derive(Default)]
    pub(crate) struct FakeInput {
        pub(crate) chunks: VecDeque<Vec<u8>>,
        pub(crate) eof: bool,
        pub(crate) after_read: Option<Box<dyn FnOnce()>>,
        pub(crate) consumed: Vec<u8>,
        pub(crate) interruptions: usize,
        pub(crate) read_gate: Option<Rc<Cell<bool>>>,
    }

    impl FakeInput {
        pub(crate) fn new(bytes: &[u8], width: usize) -> Self {
            assert!(width > 0);
            Self {
                chunks: bytes.chunks(width).map(<[u8]>::to_vec).collect(),
                ..Self::default()
            }
        }
    }

    impl ByteInput for FakeInput {
        fn try_read(&mut self, target: &mut [u8]) -> io::Result<usize> {
            if self.read_gate.as_ref().is_some_and(|gate| !gate.get()) {
                return Err(ErrorKind::WouldBlock.into());
            }
            if self.interruptions > 0 {
                self.interruptions -= 1;
                return Err(ErrorKind::Interrupted.into());
            }
            let Some(mut chunk) = self.chunks.pop_front() else {
                return if self.eof {
                    Ok(0)
                } else {
                    Err(ErrorKind::WouldBlock.into())
                };
            };
            let count = target.len().min(chunk.len());
            target[..count].copy_from_slice(&chunk[..count]);
            chunk.drain(..count);
            if !chunk.is_empty() {
                self.chunks.push_front(chunk);
            }
            self.consumed.extend_from_slice(&target[..count]);
            if let Some(after) = self.after_read.take() {
                after();
            }
            Ok(count)
        }
    }

    /// A PTY whose child side reads from `output` and whose master side records every offer.
    #[derive(Default)]
    pub(crate) struct FakePty {
        pub(crate) output: FakeInput,
        pub(crate) reads: usize,
        pub(crate) written: Vec<u8>,
        pub(crate) offers: Vec<Vec<u8>>,
        pub(crate) redraw_after_write: Option<(usize, Vec<u8>)>,
        pub(crate) after_next_write: Option<Box<dyn FnOnce()>>,
        pub(crate) blocked: bool,
        pub(crate) failure: Option<ErrorKind>,
        pub(crate) fail_resize: bool,
        pub(crate) max_write: usize,
        pub(crate) sizes: Vec<TerminalSize>,
        pub(crate) busy_tape: Option<crate::runtime::preview::test_support::BusyTape>,
        pub(crate) trace_human_enter: bool,
    }

    impl FakePty {
        pub(crate) fn new(output: &[u8], width: usize) -> Self {
            Self {
                output: FakeInput::new(output, width),
                max_write: usize::MAX,
                ..Self::default()
            }
        }
    }

    impl ByteInput for FakePty {
        fn try_read(&mut self, target: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            self.output.try_read(target)
        }
    }

    impl PtyIo for FakePty {
        fn wait_writable(&mut self, _: Instant) -> io::Result<()> {
            if self.blocked {
                Err(ErrorKind::TimedOut.into())
            } else {
                Ok(())
            }
        }

        fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let result = (|| {
                assert!(!bytes.is_empty());
                if self.blocked {
                    return Err(ErrorKind::WouldBlock.into());
                }
                self.offers.push(bytes.to_vec());
                if let Some(kind) = self.failure {
                    return Err(io::Error::new(kind, "fixture PTY write failure"));
                }
                let count = bytes.len().min(self.max_write);
                self.written.extend_from_slice(&bytes[..count]);
                if count > 0
                    && let Some(after) = self.after_next_write.take()
                {
                    after();
                }
                if self
                    .redraw_after_write
                    .as_ref()
                    .is_some_and(|(offset, _)| *offset == self.written.len())
                {
                    let (_, redraw) = self
                        .redraw_after_write
                        .take()
                        .expect("a queued redraw at the accepted boundary");
                    self.output.chunks.push_back(redraw);
                }
                Ok(count)
            })();
            if let Some(tape) = &self.busy_tape {
                let human = bytes == b"\r" && std::mem::take(&mut self.trace_human_enter);
                tape.pty(bytes, &result, human);
            }
            result
        }

        fn resize(&mut self, size: TerminalSize) -> Result<()> {
            ensure(!self.fail_resize, "fixture PTY resize failure")?;
            self.sizes.push(size);
            Ok(())
        }

        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[derive(Default)]
    pub(crate) struct FakeDisplay {
        pub(crate) bytes: Vec<u8>,
        pub(crate) blocked: bool,
        pub(crate) broken: bool,
        pub(crate) max_write: Option<usize>,
    }

    impl Display for FakeDisplay {
        fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.broken {
                return Err(ErrorKind::BrokenPipe.into());
            }
            if self.blocked {
                return Err(ErrorKind::WouldBlock.into());
            }
            let count = bytes.len().min(self.max_write.unwrap_or(bytes.len()));
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn try_flush(&mut self) -> io::Result<()> {
            if self.blocked {
                Err(ErrorKind::WouldBlock.into())
            } else {
                Ok(())
            }
        }
    }
}
