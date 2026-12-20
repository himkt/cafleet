use std::io::ErrorKind;
use std::time::Instant;

use rusqlite::{Connection, DropBehavior};

use crate::broker::PreviewReservation;
use crate::coding_agent::terminal::LiteralFraming;
use crate::error::CafleetError;

use super::super::marker::{Activity, WriteEvidence, close_paste};
use super::super::transport::{DrainedInput, InputDrain, PreviewReadiness};
use super::super::{ByteInput, ProgrammaticWrite, PtyIo, Result, Transport, error, io_error};
use super::accounting::{self, Accounting};
use super::{Continuation, MessagePty, Preview, preview_transaction};
use crate::time::Clock;

pub(super) enum LiteralResult {
    Complete {
        evidence: WriteEvidence,
        completed_at: String,
        accounting: Accounting,
    },
    Deferred,
}

enum WriteStep {
    Refresh,
    Wait,
    Stop(LiteralResult),
}

pub(super) struct LiteralAttempt<'a> {
    frame: Vec<u8>,
    paste_open: usize,
    insertion: String,
    initial: &'a Preview,
    activity: Activity,
    framing: LiteralFraming,
    paste_mode: bool,
    echoed: usize,
    pub(super) offset: usize,
    pub(super) stamp: Option<String>,
    unknown: bool,
    pub(super) verified_chat: u64,
}

impl<'a> LiteralAttempt<'a> {
    pub(super) fn new(
        frame: Vec<u8>,
        insertion: String,
        initial: &'a Preview,
        transport: &Transport,
        framing: LiteralFraming,
    ) -> Self {
        let paste_open = if framing == LiteralFraming::BracketedPaste {
            cafleet_terminal::input::PASTE_START.len()
        } else {
            0
        };
        Self {
            frame,
            paste_open,
            insertion,
            initial,
            activity: Activity::read(transport),
            framing,
            paste_mode: transport.bracketed_paste(),
            echoed: 0,
            offset: 0,
            stamp: None,
            unknown: false,
            verified_chat: initial.screen.screen_seq,
        }
    }

    pub(super) fn possible_write(&self) -> bool {
        self.offset != 0 || self.unknown
    }

    pub(super) fn close_interrupted(&self, pty: &mut impl PtyIo, clock: &dyn Clock) -> Result<()> {
        if self.unknown && self.paste_open != 0 {
            return Err(error("uncertain bracketed paste framing"));
        }
        close_paste(pty, clock, &self.frame, self.offset)
    }

    fn matches_editor(&mut self, preview: &Preview) -> bool {
        let Preview { screen, inspection } = preview;
        let initial = &self.initial.screen;
        if (screen.rows, screen.cols, screen.alternate_screen)
            != (initial.rows, initial.cols, initial.alternate_screen)
            || inspection.live_composer() != self.initial.inspection.live_composer()
            || inspection.layout_name() != self.initial.inspection.layout_name()
        {
            return false;
        }
        let Some(current) = inspection
            .notification()
            .filter(|editor| editor.admission && editor.complete)
        else {
            return false;
        };
        self.verified_chat = screen.screen_seq;
        let editor = self
            .initial
            .inspection
            .notification()
            .expect("attempt began in verified chat");
        let caret = editor.caret.expect("original draft has an admitted caret");
        let (before, after) = editor.text.split_at(caret);
        let Some(echo) = current
            .text
            .strip_prefix(before)
            .and_then(|text| text.strip_suffix(after))
        else {
            return false;
        };
        let accepted = self
            .offset
            .saturating_sub(self.paste_open)
            .min(self.insertion.len());
        if echo.len() < self.echoed
            || echo.len() > accepted
            || !self.insertion.starts_with(echo)
            || current.caret != Some(caret + echo.len())
        {
            return false;
        }
        self.echoed = echo.len();
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write<I: ByteInput, P: PtyIo>(
        &mut self,
        conn: &mut Connection,
        io: &mut MessagePty<'_, I, P>,
        proof: DrainedInput,
        reservation: &PreviewReservation,
        reserved_at: &str,
        sender: i64,
        deadline: Instant,
        valid: &mut impl FnMut(&Connection) -> Result<bool>,
        blocked: impl Fn() -> bool,
        refresh: &mut impl FnMut(&mut MessagePty<'_, I, P>, Instant, u64) -> Result<Continuation>,
    ) -> Result<LiteralResult> {
        let observation_gaps = proof.observation_gap_count();
        let mut first_proof = Some(proof);
        loop {
            if blocked() || io.clock.now() >= deadline {
                return Ok(LiteralResult::Deferred);
            }
            let proof = if let Some(proof) = first_proof.take() {
                proof
            } else {
                let fresh = refresh(io, deadline, self.verified_chat)?;
                if !matches!(fresh.drain, InputDrain::Quiescent)
                    || blocked()
                    || fresh
                        .preview
                        .as_ref()
                        .is_some_and(|preview| !self.matches_editor(preview))
                {
                    return Ok(LiteralResult::Deferred);
                }
                let Some(proof) = io.transport.take_input_drain() else {
                    return Ok(LiteralResult::Deferred);
                };
                proof
            };
            if proof.observation_gap_count() != observation_gaps
                || !self.transport_matches(io.transport)
            {
                return Ok(LiteralResult::Deferred);
            }
            let step = preview_transaction(conn, deadline, valid, |mut tx| {
                reservation.validate(&tx, reserved_at)?;
                if blocked() {
                    return Ok(WriteStep::Stop(LiteralResult::Deferred));
                }
                match io
                    .transport
                    .preview_ready(&proof, io.outer, io.pty, deadline)?
                {
                    PreviewReadiness::Ready if !blocked() => {}
                    PreviewReadiness::Changed | PreviewReadiness::Interrupted
                        if self.offset != 0 =>
                    {
                        return Ok(WriteStep::Refresh);
                    }
                    _ => return Ok(WriteStep::Stop(LiteralResult::Deferred)),
                }
                self.stamp.get_or_insert_with(|| io.clock.wall_stamp());
                let write = io.transport.write_preview(
                    &proof,
                    io.pty,
                    &self.frame[self.offset..],
                    deadline,
                );
                match write {
                    Ok(ProgrammaticWrite::Complete { bytes }) => {
                        assert_eq!(bytes, self.frame.len() - self.offset);
                        self.offset += bytes;
                        let completed_at = io.clock.wall_stamp();
                        let evidence = WriteEvidence::capture(
                            reservation.message_id,
                            usize::try_from(reservation.written)
                                .expect("written count fits the part index"),
                            sender,
                            self.framing,
                            io.transport,
                            Some(self.verified_chat),
                        );
                        let accounting =
                            accounting::record(&tx, reservation, reserved_at, &completed_at);
                        tx.set_drop_behavior(DropBehavior::Ignore);
                        Ok(WriteStep::Stop(LiteralResult::Complete {
                            evidence,
                            completed_at,
                            accounting,
                        }))
                    }
                    Ok(ProgrammaticWrite::Partial { bytes }) => {
                        assert!((1..self.frame.len() - self.offset).contains(&bytes));
                        self.offset += bytes;
                        Ok(WriteStep::Refresh)
                    }
                    Ok(ProgrammaticWrite::Pending) => Ok(WriteStep::Wait),
                    Err(CafleetError::DeadlineExceeded) => {
                        Ok(WriteStep::Stop(LiteralResult::Deferred))
                    }
                    Err(cause) => {
                        self.unknown = true;
                        Err(cause)
                    }
                }
            })?;
            match step {
                Some(WriteStep::Stop(result)) => return Ok(result),
                Some(WriteStep::Refresh) => {}
                Some(WriteStep::Wait) => {
                    if blocked() || io.clock.now() >= deadline {
                        return Ok(LiteralResult::Deferred);
                    }
                    match io.pty.wait_writable(deadline) {
                        Ok(()) => {}
                        Err(cause) if cause.kind() == ErrorKind::Interrupted => {}
                        Err(cause) if cause.kind() == ErrorKind::TimedOut => {
                            return Ok(LiteralResult::Deferred);
                        }
                        Err(cause) => return Err(io_error(cause)),
                    }
                }
                None => return Ok(LiteralResult::Deferred),
            }
        }
    }

    fn transport_matches(&self, transport: &Transport) -> bool {
        !transport.manual_input_pending()
            && transport.preview_screen_current()
            && transport.observation_complete()
            && transport.bracketed_paste() == self.paste_mode
            && Activity::read(transport) == self.activity
    }
}
