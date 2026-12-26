use crate::broker::runtime as storage;
use crate::broker::runtime::ObservedTransition;
use crate::broker::runtime::PersistenceMode;
use crate::broker::runtime::RunRecord;
use crate::broker::runtime::RunnerDiagnosticSource;
use crate::db::SharedDeadline;
use crate::db::with_shared_database_deadline;
use crate::runtime::diagnostics::RunnerDiagnostics;
use crate::runtime::*;
use rusqlite::Connection;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use std::sync::mpsc::TrySendError;
use std::time::Duration;
use std::time::Instant;

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum WriterBoundary {
    Receive,
    Persist,
    Flush,
}

/// Equal to the connection's busy timeout, so one worker step waits at most as long as one
/// contended statement may.
const WRITER_STEP_BOUND: Duration = Duration::from_secs(5);
const WRITER_JOIN_GRACE: Duration = Duration::from_millis(50);
const DIAGNOSTIC_FLUSH_BOUND: Duration = Duration::from_millis(500);
const DIAGNOSTIC_FLUSH_RETRY: Duration = Duration::from_secs(1);
const REJECTED_DELIVERY_HISTORY: usize = 4096;

#[cfg(test)]
pub(crate) trait WriterHooks: Send + Sync {
    fn before(&self, boundary: WriterBoundary, bound: &StepBound) -> Result<()>;
}

/// One worker step's limits: real time for the step itself, so a virtual-time jump never
/// expires it, and the shutdown deadline on the worker's clock.
pub(crate) struct StepBound {
    until: Instant,
    shutdown: SharedDeadline,
    clock: Arc<dyn crate::time::Clock>,
}
impl StepBound {
    fn new(shutdown: &SharedDeadline, clock: &Arc<dyn crate::time::Clock>) -> Self {
        Self::within(WRITER_STEP_BOUND, shutdown, clock)
    }
    fn within(
        limit: Duration,
        shutdown: &SharedDeadline,
        clock: &Arc<dyn crate::time::Clock>,
    ) -> Self {
        Self {
            until: Instant::now() + limit,
            shutdown: shutdown.clone(),
            clock: clock.clone(),
        }
    }
    pub(crate) fn check(&self) -> Result<()> {
        let shutdown = *self.shutdown.lock().expect("writer shutdown deadline");
        if Instant::now() >= self.until || shutdown.is_some_and(|end| self.clock.now() >= end) {
            return Err(CafleetError::DeadlineExceeded);
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct WriterStatus {
    pub(crate) pending_count: u64,
    pub(crate) gap_count: u64,
    pub(crate) diagnostic: Option<String>,
}
/// Why `try_submit` refused a transition, which decides how the controller routes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetainReason {
    EvidenceInvalid,
    ChannelFull,
    Stopped,
    SequenceRegressed,
    Fenced,
}
#[derive(Debug)]
pub(crate) struct RetainedTransition {
    pub(crate) transition: ObservedTransition,
    pub(crate) cause: CafleetError,
    pub(crate) reason: RetainReason,
}
#[derive(Default)]
struct Mailbox {
    pending: u64,
    gaps: u64,
    diagnostic: Option<String>,
    last_sequence: i64,
    stop: bool,
    fenced: bool,
    rejected_deliveries: VecDeque<i64>,
    deadline: SharedDeadline,
}
impl Mailbox {
    fn failure(&mut self, cause: &CafleetError) -> Option<String> {
        self.gaps = self.gaps.checked_add(1).expect("writer gap count overflow");
        let message = cause.message().into_owned();
        let diagnostic = (self.diagnostic.as_deref() != Some(message.as_str()))
            .then(|| format!("event writer: {message}"));
        self.diagnostic = Some(message);
        diagnostic
    }
    fn fence(&mut self, cause: &CafleetError, discarded: u64) -> String {
        self.pending = self
            .pending
            .checked_sub(discarded)
            .expect("discarded transitions were accepted");
        self.gaps = self
            .gaps
            .checked_add(discarded)
            .expect("writer gap count overflow");
        let diagnostic = format!("event writer fenced: {}", cause.message());
        self.diagnostic = Some(diagnostic.clone());
        self.fenced = true;
        diagnostic
    }
    fn deadline(&self) -> Option<Instant> {
        *self.deadline.lock().expect("writer shutdown deadline")
    }
    fn success(&mut self) {
        self.diagnostic = None;
    }
}
pub(crate) struct EventWriter {
    sender: mpsc::SyncSender<Box<ObservedTransition>>,
    mailbox: Arc<Mutex<Mailbox>>,
    thread: Option<std::thread::JoinHandle<()>>,
    clock: Arc<dyn crate::time::Clock>,
    diagnostics: RunnerDiagnostics,
}
impl EventWriter {
    pub(crate) fn start(
        database_url: String,
        run: RunRecord,
        lock: Arc<RunLock>,
        clock: Arc<dyn crate::time::Clock>,
        diagnostics: RunnerDiagnostics,
    ) -> Result<Self> {
        Self::start_worker(
            database_url,
            run,
            lock,
            clock,
            diagnostics,
            #[cfg(test)]
            crate::runtime::writer::test_support::default_writer_hooks(),
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with_hooks(
        database_url: String,
        run: RunRecord,
        lock: Arc<RunLock>,
        clock: Arc<dyn crate::time::Clock>,
        hooks: Arc<dyn WriterHooks>,
        diagnostics: RunnerDiagnostics,
    ) -> Result<Self> {
        Self::start_worker(database_url, run, lock, clock, diagnostics, hooks)
    }

    fn start_worker(
        database_url: String,
        run: RunRecord,
        lock: Arc<RunLock>,
        clock: Arc<dyn crate::time::Clock>,
        diagnostics: RunnerDiagnostics,
        #[cfg(test)] hooks: Arc<dyn WriterHooks>,
    ) -> Result<Self> {
        let mut conn = crate::db::connect(&database_url)?;
        with_database_deadline(&mut conn, clock.now() + Duration::from_secs(1), |conn| {
            lock.validate(conn, &run.owner())
        })?;
        let (sender, receiver) = mpsc::sync_channel(64);
        let mailbox = Arc::new(Mutex::new(Mailbox::default()));
        let shutdown = mailbox.lock().expect("writer mailbox").deadline.clone();
        let worker = Worker {
            conn,
            run,
            lock,
            mailbox: mailbox.clone(),
            receiver,
            queue: VecDeque::new(),
            shutdown,
            flush_next: clock.now(),
            diagnostics: diagnostics.clone(),
            clock: clock.clone(),
            #[cfg(test)]
            hooks,
        };
        let thread = std::thread::Builder::new()
            .name("cafleet-events".into())
            .spawn(move || worker.serve())
            .map_err(io_error)?;
        Ok(Self {
            sender,
            mailbox,
            thread: Some(thread),
            clock,
            diagnostics,
        })
    }
    /// The runner diagnostics buffer this writer flushes.
    pub(crate) fn diagnostics(&self) -> &RunnerDiagnostics {
        &self.diagnostics
    }
    pub(crate) fn try_submit(
        &self,
        mut transition: ObservedTransition,
    ) -> std::result::Result<(), Box<RetainedTransition>> {
        let event_seq = transition.event_seq;
        let mut state = self.mailbox.lock().expect("writer mailbox");
        let (reason, cause) = if state.fenced {
            (RetainReason::Fenced, error("event writer is fenced"))
        } else if state.stop {
            (RetainReason::Stopped, error("event writer is stopped"))
        } else if event_seq <= state.last_sequence {
            (
                RetainReason::SequenceRegressed,
                error("accepted event sequence regressed"),
            )
        } else if let Err(cause) = storage::validate_evidence(&transition.evidence_json) {
            (RetainReason::EvidenceInvalid, cause)
        } else if let Err(TrySendError::Full(original) | TrySendError::Disconnected(original)) =
            self.sender.try_send(Box::new(transition))
        {
            transition = *original;
            (
                RetainReason::ChannelFull,
                error("runtime observation channel is full or unavailable"),
            )
        } else {
            state.pending = state
                .pending
                .checked_add(1)
                .expect("writer pending overflow");
            assert!(state.pending <= 128, "bounded accepted writer capacity");
            state.last_sequence = event_seq;
            return Ok(());
        };
        let diagnostic = if matches!(reason, RetainReason::EvidenceInvalid | RetainReason::Fenced) {
            None
        } else {
            state.failure(&cause)
        };
        drop(state);
        if let Some(diagnostic) = diagnostic {
            self.diagnostics.record(
                RunnerDiagnosticSource::EventWriter,
                &diagnostic,
                &self.clock.wall_stamp(),
            );
        }
        Err(Box::new(RetainedTransition {
            transition,
            cause,
            reason,
        }))
    }
    #[cfg(test)]
    pub(crate) fn submit(&self, transition: ObservedTransition) -> Result<()> {
        self.try_submit(transition)
            .map_err(|retained| retained.cause)
    }
    #[cfg(test)]
    pub(crate) fn joined(&self) -> bool {
        self.thread.is_none()
    }
    pub(crate) fn status(&self) -> WriterStatus {
        let state = self.mailbox.lock().expect("writer mailbox");
        WriterStatus {
            pending_count: state.pending,
            gap_count: state.gaps,
            diagnostic: state.diagnostic.clone(),
        }
    }
    pub(crate) fn diagnostic(&self) -> Option<String> {
        self.status().diagnostic
    }
    pub(super) fn delivery_result_failure(&self, input_id: i64) -> Option<&'static str> {
        let state = self.mailbox.lock().expect("writer mailbox");
        if state.rejected_deliveries.contains(&input_id) {
            Some("the first delivery result was rejected")
        } else if state.fenced || state.stop {
            Some("the delivery result writer is unavailable")
        } else {
            None
        }
    }
    pub(crate) fn set_deadline(&mut self, until: Instant) {
        let state = self.mailbox.lock().expect("writer mailbox");
        let mut deadline = state.deadline.lock().expect("writer shutdown deadline");
        *deadline = Some(deadline.map_or(until, |old| old.min(until)));
    }
    pub(crate) fn begin_shutdown(&mut self, until: Instant) {
        self.set_deadline(until);
        self.mailbox.lock().expect("writer mailbox").stop = true;
    }
    /// Joins the worker once it finishes or the shutdown deadline plus a short grace passes; an
    /// in-flight step aborts at the shutdown deadline, so the join returns.
    pub(crate) fn finish(&mut self, until: Instant) -> (u64, u64) {
        self.begin_shutdown(until);
        let until = self
            .mailbox
            .lock()
            .expect("writer mailbox")
            .deadline()
            .expect("shutdown deadline");
        if let Some(thread) = self.thread.take() {
            let join_by = until + WRITER_JOIN_GRACE;
            while !thread.is_finished() && self.clock.now() < join_by {
                nap_until(self.clock.as_ref(), join_by);
            }
            thread.join().expect("writer processing is panic-free");
        }
        let state = self.mailbox.lock().expect("writer mailbox");
        let unsaved = if state.diagnostic.is_some() {
            state.gaps
        } else {
            0
        };
        (state.pending, unsaved)
    }
}
impl Drop for EventWriter {
    fn drop(&mut self) {
        let until = self
            .mailbox
            .lock()
            .expect("writer mailbox")
            .deadline()
            .unwrap_or_else(|| self.clock.now() + Duration::from_secs(4));
        self.finish(until);
    }
}

struct Worker {
    conn: Connection,
    run: RunRecord,
    lock: Arc<RunLock>,
    mailbox: Arc<Mutex<Mailbox>>,
    receiver: mpsc::Receiver<Box<ObservedTransition>>,
    queue: VecDeque<Box<ObservedTransition>>,
    shutdown: SharedDeadline,
    flush_next: Instant,
    diagnostics: RunnerDiagnostics,
    clock: Arc<dyn crate::time::Clock>,
    #[cfg(test)]
    hooks: Arc<dyn WriterHooks>,
}
impl Worker {
    fn serve(mut self) {
        let mut retry = Duration::from_millis(100);
        let mut next = self.clock.now();
        loop {
            {
                let state = self.mailbox.lock().expect("writer mailbox");
                if state.deadline().is_some_and(|end| self.clock.now() >= end) {
                    break;
                }
                if state.stop && state.pending == 0 {
                    break;
                }
            }
            self.flush_diagnostics();
            if self.clock.now() < next {
                nap_until(self.clock.as_ref(), next);
                continue;
            }
            match self.step() {
                Ok(()) => {
                    retry = Duration::from_millis(100);
                    next = self.clock.now();
                }
                Err(cause) => {
                    let diagnostic = self.mailbox.lock().expect("writer mailbox").failure(&cause);
                    if let Some(diagnostic) = diagnostic {
                        self.diagnostics.record(
                            RunnerDiagnosticSource::EventWriter,
                            &diagnostic,
                            &self.clock.wall_stamp(),
                        );
                    }
                    next = self.clock.now() + retry;
                    retry = (retry * 2).min(Duration::from_secs(2));
                }
            }
            if self.mailbox.lock().expect("writer mailbox").pending == 0 {
                self.clock.sleep(Duration::from_millis(2));
            }
        }
    }
    fn step(&mut self) -> Result<()> {
        if self.mailbox.lock().expect("writer mailbox").fenced {
            return Ok(());
        }
        let bound = StepBound::new(&self.shutdown, &self.clock);
        if !self.receive(&bound)? {
            return Ok(());
        }
        self.persist_front(&bound)
    }
    /// Returns `false` when a test hook ends this pass before any persistence.
    fn receive(&mut self, bound: &StepBound) -> Result<bool> {
        while self.queue.len() < 64 {
            #[cfg(test)]
            match self.hooks.before(WriterBoundary::Receive, bound) {
                Ok(()) => {}
                Err(CafleetError::DeadlineExceeded) => return Ok(false),
                Err(cause) => return Err(cause),
            }

            bound.check()?;
            match self.receiver.try_recv() {
                Ok(transition) => self.queue.push_back(transition),
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }
        Ok(true)
    }
    /// Persists the queue front. A permanent failure is replaced within this step by its rejection
    /// event under a fresh bound, so it opens no gap; a rejection that fails permanently fences the
    /// writer. A transient failure returns for the ordinary retry backoff.
    fn persist_front(&mut self, bound: &StepBound) -> Result<()> {
        if self.queue.is_empty() {
            return Ok(());
        }
        let cause = match self.persist(bound) {
            Ok(()) => return Ok(()),
            Err(cause) if cause.transient_storage() => return Err(cause),
            Err(cause) => cause,
        };
        let front = self.queue.front().expect("a failed persist has a front");
        if storage::is_event_rejection(front) {
            self.fence(&cause);
            return Ok(());
        }
        if front.kind == storage::RuntimeEventKind::InputDeliveryResult {
            let input_id = front
                .cause_json
                .as_ref()
                .and_then(|cause| cause["input_id"].as_i64())
                .expect("an admitted delivery result names its input");
            let mut state = self.mailbox.lock().expect("writer mailbox");
            if state.rejected_deliveries.len() == REJECTED_DELIVERY_HISTORY {
                state.rejected_deliveries.pop_front();
            }
            state.rejected_deliveries.push_back(input_id);
        }
        let screen_seq = front.evidence_json["screen_seq"]
            .as_u64()
            .expect("try_submit validated the front's evidence");
        let at = self.clock.wall_stamp();
        self.diagnostics.record(
            RunnerDiagnosticSource::EventWriter,
            &format!(
                "event writer rejected {} event {}: {}",
                front.kind.as_str(),
                front.event_seq,
                cause.message()
            ),
            &at,
        );
        let replacement =
            match storage::event_rejected_transition(&self.run, front, screen_seq, &cause, &at) {
                Ok(replacement) => replacement,
                Err(failure) => {
                    self.fence(&failure);
                    return Ok(());
                }
            };
        **self
            .queue
            .front_mut()
            .expect("a failed persist has a front") = replacement;
        match self.persist(&StepBound::new(&self.shutdown, &self.clock)) {
            Ok(()) => Ok(()),
            Err(cause) if cause.transient_storage() => Err(cause),
            Err(cause) => {
                self.fence(&cause);
                Ok(())
            }
        }
    }
    fn persist(&mut self, bound: &StepBound) -> Result<()> {
        let transition = self.queue.front().expect("persist requires a front");
        #[cfg(test)]
        self.hooks.before(WriterBoundary::Persist, bound)?;

        with_shared_database_deadline(&mut self.conn, bound.until, &self.shutdown, |conn| {
            self.lock.validate(conn, &self.run.owner())?;
            storage::persist_transition(conn, &self.run.owner(), transition, PersistenceMode::Live)
                .map(|_| ())
        })?;
        self.queue.pop_front();
        let mut state = self.mailbox.lock().expect("writer mailbox");
        state.pending = state.pending.checked_sub(1).expect("accepted writer count");
        state.success();
        Ok(())
    }
    /// Discards every accepted transition, the channel's included, and accepts no more.
    fn fence(&mut self, cause: &CafleetError) {
        let mut state = self.mailbox.lock().expect("writer mailbox");
        let mut discarded = self.queue.len();
        self.queue.clear();
        while self.receiver.try_recv().is_ok() {
            discarded += 1;
        }
        let diagnostic = state.fence(
            cause,
            u64::try_from(discarded).expect("bounded writer capacity"),
        );
        drop(state);
        self.diagnostics.record(
            RunnerDiagnosticSource::EventWriter,
            &diagnostic,
            &self.clock.wall_stamp(),
        );
    }
    /// Writes buffered runner diagnostics once the retry time arrives. A flush never records a
    /// writer failure, so it cannot open an observation gap.
    fn flush_diagnostics(&mut self) {
        if self.clock.now() < self.flush_next || !self.diagnostics.pending() {
            return;
        }
        let (entries, dropped) = self.diagnostics.drain();
        let bound = StepBound::within(DIAGNOSTIC_FLUSH_BOUND, &self.shutdown, &self.clock);
        let at = self.clock.wall_stamp();
        match self.write_diagnostics(&bound, &entries, dropped, &at) {
            Ok(()) => self.flush_next = self.clock.now(),
            Err(cause) => {
                if cause.transient_storage() {
                    self.diagnostics.restore(entries, dropped);
                } else {
                    self.diagnostics.discard(&entries, dropped);
                }
                self.flush_next = self.clock.now() + DIAGNOSTIC_FLUSH_RETRY;
            }
        }
    }
    fn write_diagnostics(
        &mut self,
        bound: &StepBound,
        entries: &[storage::RunnerDiagnosticEntry],
        dropped: u64,
        at: &str,
    ) -> Result<()> {
        #[cfg(test)]
        self.hooks.before(WriterBoundary::Flush, bound)?;

        with_shared_database_deadline(&mut self.conn, bound.until, &self.shutdown, |conn| {
            self.lock.validate(conn, &self.run.owner())?;
            storage::persist_runner_diagnostics(conn, &self.run.owner(), entries, dropped, at)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::writer::test_support::*;
    use crate::runtime::writer::*;
    use crate::time::Clock;
    use crate::time::test_support::TestClock;
    use std::time::Duration;

    fn clock() -> Arc<TestClock> {
        crate::runtime::test_support::virtual_clock()
    }

    fn until(clock: &TestClock) -> Instant {
        clock.now() + Duration::from_secs(2)
    }

    mod worker {
        use crate::runtime::writer::tests::*;

        #[test]
        fn writer_worker_receive_stall_pins_64_channel_slots_and_returns_the_failed_original() {
            let clock = clock();
            let fixture = WriterFixture::new();
            let hooks = Arc::new(Hooks::default());
            hooks.pause(WriterBoundary::Receive);
            let mut writer = start_on(&fixture, hooks.clone(), &clock);
            let release = Release(hooks.clone());
            hooks.wait(WriterBoundary::Receive, 1);
            for sequence in 1..=64 {
                assert!(writer.try_submit(transition(&fixture, sequence)).is_ok());
            }
            let original = transition(&fixture, 65);
            let rejected = writer
                .try_submit(original.clone())
                .expect_err("channel pressure returns the original");
            assert_eq!(rejected.transition, original);
            assert_eq!(rejected.reason, RetainReason::ChannelFull);
            let status = writer.status();
            assert_eq!(status.pending_count, 64);
            assert!(status.diagnostic.is_some());
            assert!(status.gap_count > 0);
            assert_eq!(committed(&fixture), 0);
            drop(release);
            yield_until(|| writer.status().pending_count == 0);
            assert_eq!(committed(&fixture), 64);
            writer.try_submit(rejected.transition).unwrap();
            assert_eq!(writer.finish(until(&clock)), (0, 0));
            assert_eq!(committed(&fixture), 65);
        }
    }

    mod step_bound {
        use crate::runtime::writer::tests::*;

        fn assert_interrupted(mut writer: EventWriter, hooks: &Hooks) {
            let started = Instant::now();
            let until = started + Duration::from_millis(200);
            let (pending, _) = writer.finish(until);
            assert!(Instant::now() >= until);
            assert!(started.elapsed() < Duration::from_secs(1));
            assert!(writer.joined());
            assert_eq!(pending, 1);
            assert_eq!(hooks.calls(WriterBoundary::Persist), 1);
            let (entries, _) = writer.diagnostics().snapshot();
            assert!(
                entries
                    .iter()
                    .all(|entry| !entry.message.starts_with("event writer rejected"))
            );
        }

        #[test]
        fn writer_finish_interrupts_a_database_lock_wait_before_joining() {
            let fixture = WriterFixture::new();
            let hooks = Arc::new(Hooks::default());
            let busy = hooks.observe_database_wait();
            let writer = start(&fixture, hooks.clone());
            fixture
                .fixture
                .conn
                .execute_batch("BEGIN IMMEDIATE")
                .unwrap();
            writer.submit(transition(&fixture, 1)).unwrap();
            busy.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_interrupted(writer, &hooks);
            fixture.fixture.conn.execute_batch("ROLLBACK").unwrap();
            assert_eq!(committed(&fixture), 0);
        }

        #[test]
        fn writer_finish_interrupts_a_statement_without_replacing_the_original() {
            let fixture = WriterFixture::new();
            let conn = &fixture.fixture.conn;
            conn.execute_batch(
                "CREATE TABLE slow_rows(value INTEGER);
                 INSERT INTO slow_rows WITH RECURSIVE counter(x) AS
                    (VALUES(0) UNION ALL SELECT x+1 FROM counter WHERE x<2000)
                    SELECT x FROM counter;
                 CREATE TRIGGER slow_event_insert BEFORE INSERT ON member_runtime_events
                    BEGIN SELECT count(*) FROM slow_rows a, slow_rows b, slow_rows c; END",
            )
            .unwrap();
            let hooks = Arc::new(Hooks::default());
            let writer = start(&fixture, hooks.clone());
            conn.busy_timeout(Duration::ZERO).unwrap();
            writer.submit(transition(&fixture, 1)).unwrap();
            hooks.wait(WriterBoundary::Persist, 1);
            wait_until(|| match conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK") {
                Ok(()) => false,
                Err(error) => {
                    assert_eq!(
                        error.sqlite_error_code(),
                        Some(rusqlite::ErrorCode::DatabaseBusy)
                    );
                    true
                }
            });
            assert_interrupted(writer, &hooks);
            assert_eq!(committed(&fixture), 0);
        }
    }

    mod rejection {
        use crate::broker::runtime::RuntimeEventKind;
        use crate::broker::runtime::RuntimeEventRecord;
        use crate::runtime::writer::tests::*;

        const REJECT_OBSERVER_ERROR: crate::db::test_support::FaultPlan =
            crate::db::test_support::FaultPlan::Abort {
                trigger: "reject_observer_error",
                on: "BEFORE UPDATE OF payload_json ON member_runtime_events WHEN json_extract(NEW.payload_json, '$.cause.kind')='observer_error'",
                message: "injected kind rejection",
            };

        fn event_at(fixture: &WriterFixture, sequence: i64) -> RuntimeEventRecord {
            let id: i64 = fixture
                .fixture
                .conn
                .query_row(
                    "SELECT event_id FROM member_runtime_events WHERE run_id=?1 AND event_seq=?2",
                    rusqlite::params![fixture.fixture.run.run_id, sequence],
                    |row| row.get(0),
                )
                .unwrap();
            storage::get_event(&fixture.fixture.conn, id).unwrap().event
        }

        fn assert_rejection(event: &RuntimeEventRecord, rejected: &ObservedTransition) {
            assert_eq!(event.kind, RuntimeEventKind::RunnerDegraded);
            assert_eq!(event.event_seq, rejected.event_seq);
            let cause = &event.payload_json["cause"];
            assert_eq!(
                cause
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                ["kind", "rejected_kind", "rejected_observed_at", "error"]
            );
            assert_eq!(cause["kind"], "event_rejected");
            assert_eq!(cause["rejected_kind"], rejected.kind.as_str());
            assert_eq!(cause["rejected_observed_at"], rejected.observed_at.as_str());
            assert!(
                cause["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("injected kind rejection")),
                "{cause}"
            );
            assert_eq!(
                event.payload_json["director_action"],
                serde_json::Value::Null
            );
            assert_eq!(
                event.payload_json["evidence"]["screen_seq"],
                rejected.evidence_json["screen_seq"]
            );
        }

        #[test]
        fn writer_replaces_a_permanent_failure_with_its_rejection_and_continues_without_a_gap() {
            let clock = clock();
            let mut fixture = WriterFixture::new();
            REJECT_OBSERVER_ERROR.arm(&mut fixture.fixture.conn);
            let mut writer = start_on(&fixture, Arc::new(Hooks::default()), &clock);
            let rejected = transition(&fixture, 1);
            assert!(writer.try_submit(rejected.clone()).is_ok());
            yield_until(|| committed(&fixture) == 1 && writer.status().pending_count == 0);
            let replaced = writer.status();
            assert_eq!(replaced.diagnostic, None, "{replaced:?}");
            assert_eq!(replaced.gap_count, 0, "{replaced:?}");
            assert_rejection(&event_at(&fixture, 1), &rejected);
            REJECT_OBSERVER_ERROR.clear(&mut fixture.fixture.conn);
            let next = transition(&fixture, 2);
            assert!(writer.try_submit(next.clone()).is_ok());
            yield_until(|| committed(&fixture) == 2 && writer.status().pending_count == 0);
            let continued_event = event_at(&fixture, 2);
            assert_eq!(continued_event.kind, next.kind);
            assert_eq!(continued_event.payload_json["evidence"], next.evidence_json);
            let continued = writer.status();
            assert_eq!(continued.diagnostic, None, "{continued:?}");
            assert_eq!(continued.gap_count, 0, "{continued:?}");
            assert_eq!(writer.finish(until(&clock)), (0, 0));
        }

        #[test]
        fn writer_keeps_a_transiently_failing_replacement_at_the_front_until_the_backoff_retry() {
            let clock = clock();
            let mut fixture = WriterFixture::new();
            REJECT_OBSERVER_ERROR.arm(&mut fixture.fixture.conn);
            let hooks = Arc::new(Hooks::default());
            hooks.busy_on_call(WriterBoundary::Persist, 2);
            let mut writer = start_on(&fixture, hooks.clone(), &clock);
            let rejected = transition(&fixture, 1);
            assert!(writer.try_submit(rejected.clone()).is_ok());
            hooks.wait(WriterBoundary::Flush, 1);
            REJECT_OBSERVER_ERROR.clear(&mut fixture.fixture.conn);
            let held = writer.status();
            assert_eq!(held.pending_count, 1, "{held:?}");
            assert!(
                held.diagnostic
                    .as_deref()
                    .is_some_and(|diagnostic| diagnostic.contains("fixture writer boundary busy")),
                "the transient cause takes the ordinary path: {held:?}"
            );
            assert_eq!(committed(&fixture), 0, "the retry waits for its backoff");
            clock.advance(Duration::from_millis(100));
            yield_until(|| committed(&fixture) == 1 && writer.status().pending_count == 0);
            assert_rejection(&event_at(&fixture, 1), &rejected);
            assert_eq!(writer.status().diagnostic, None);
            assert_eq!(writer.finish(until(&clock)).0, 0);
        }

        #[test]
        fn writer_fences_and_counts_both_queued_transitions_after_ownership_loss() {
            let clock = clock();
            let fixture = WriterFixture::new();
            let hooks = Arc::new(Hooks::default());
            hooks.pause(WriterBoundary::Receive);
            let mut writer = start_on(&fixture, hooks.clone(), &clock);
            let release = Release(hooks.clone());
            hooks.wait(WriterBoundary::Receive, 1);
            writer.submit(transition(&fixture, 1)).unwrap();
            writer.submit(transition(&fixture, 2)).unwrap();
            fixture
                .fixture
                .conn
                .execute(
                    "UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=?1",
                    [fixture.fixture.run.run_id],
                )
                .unwrap();
            drop(release);
            yield_until(|| writer.status().pending_count == 0);
            assert_eq!(hooks.calls(WriterBoundary::Persist), 2);
            let fenced = writer.status();
            assert_eq!(fenced.gap_count, 2);
            assert!(
                fenced
                    .diagnostic
                    .as_deref()
                    .unwrap()
                    .starts_with("event writer fenced: ")
            );
            let refused = writer.try_submit(transition(&fixture, 3)).unwrap_err();
            assert_eq!(refused.reason, RetainReason::Fenced);
            assert_eq!(writer.status().diagnostic, fenced.diagnostic);
            assert_eq!(writer.finish(until(&clock)), (0, 2));
            assert_eq!(committed(&fixture), 0);
        }
    }

    mod diagnostics_flush {
        use crate::broker::runtime::RunnerDiagnosticSource;
        use crate::runtime::writer::tests::*;

        const REJECT_DIAGNOSTICS: crate::db::test_support::FaultPlan =
            crate::db::test_support::FaultPlan::Abort {
                trigger: "reject_runner_diagnostics",
                on: "BEFORE INSERT ON member_runner_diagnostics",
                message: "injected diagnostics rejection",
            };

        const STAMP: &str = "2026-11-21T12:00:00.000000+00:00";

        fn stored(fixture: &WriterFixture) -> Vec<(String, String, i64)> {
            fixture
                .fixture
                .conn
                .prepare("SELECT source,message,count FROM member_runner_diagnostics WHERE run_id=?1 ORDER BY diagnostic_id")
                .unwrap()
                .query_map([fixture.fixture.run.run_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        fn assert_writer_healthy(writer: &EventWriter) {
            let status = writer.status();
            assert_eq!(
                status.diagnostic, None,
                "a flush never sets the writer diagnostic: {status:?}"
            );
            assert_eq!(status.gap_count, 0, "{status:?}");
        }

        fn wait_for_completed_worker_turn(hooks: &Hooks) {
            let calls = hooks.calls(WriterBoundary::Receive);
            hooks.wait(WriterBoundary::Receive, calls + 2);
        }

        #[test]
        fn writer_keeps_the_buffer_through_a_transient_flush_failure() {
            let clock = clock();
            let fixture = WriterFixture::new();
            let hooks = Arc::new(Hooks::default());
            hooks.busy_on_call(WriterBoundary::Flush, 1);
            let mut writer = start_on(&fixture, hooks.clone(), &clock);
            let diagnostics = writer.diagnostics();
            diagnostics.record(RunnerDiagnosticSource::DeferredInput, "label: held", STAMP);
            hooks.wait(WriterBoundary::Flush, 1);
            wait_for_completed_worker_turn(&hooks);
            let (held, dropped) = diagnostics.snapshot();
            assert_eq!(held.len(), 1, "a busy flush keeps its entries: {held:?}");
            assert_eq!(dropped, 0);
            assert!(stored(&fixture).is_empty());
            assert_writer_healthy(&writer);
            clock.advance(Duration::from_secs(1));
            yield_until(|| stored(&fixture).len() == 1 && diagnostics.snapshot().0.is_empty());
            assert_eq!(
                stored(&fixture),
                [("deferred_input".into(), "label: held".into(), 1)]
            );
            assert_writer_healthy(&writer);
            assert_eq!(writer.finish(until(&clock)), (0, 0));
        }

        #[test]
        fn writer_drops_a_permanently_failing_flush_and_retries_one_second_later() {
            let clock = clock();
            let mut fixture = WriterFixture::new();
            REJECT_DIAGNOSTICS.arm(&mut fixture.fixture.conn);
            let hooks = Arc::new(Hooks::default());
            let mut writer = start_on(&fixture, hooks.clone(), &clock);
            let diagnostics = writer.diagnostics();
            diagnostics.record(RunnerDiagnosticSource::PreviewSweep, "label: lost", STAMP);
            hooks.wait(WriterBoundary::Flush, 1);
            wait_for_completed_worker_turn(&hooks);
            assert_eq!(diagnostics.snapshot(), (Vec::new(), 1));
            REJECT_DIAGNOSTICS.clear(&mut fixture.fixture.conn);
            clock.advance(Duration::from_millis(999));
            wait_for_completed_worker_turn(&hooks);
            assert!(
                stored(&fixture).is_empty(),
                "the next flush waits one second after the failure"
            );
            assert_eq!(diagnostics.snapshot(), (Vec::new(), 1));
            clock.advance(Duration::from_millis(1));
            yield_until(|| !stored(&fixture).is_empty());
            assert_eq!(
                stored(&fixture),
                [(
                    "event_writer".into(),
                    "diagnostic buffer overflow: 1 entries dropped".into(),
                    1
                )]
            );
            assert_eq!(diagnostics.snapshot(), (Vec::new(), 0));
            assert_writer_healthy(&writer);
            assert_eq!(writer.finish(until(&clock)), (0, 0));
        }
    }

    #[test]
    fn writer_stale_owner_is_rejected_before_worker_start() {
        let mut fixture = WriterFixture::new();
        fixture.fixture.run.owner_epoch += 1;
        assert!(fixture.start().is_err());
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::broker::runtime::RuntimeEventKind;
    use crate::runtime::test_support::Fixture;
    use crate::runtime::writer::*;
    use crate::time::Clock;
    use crate::time::ClockKind;
    use crate::time::MonotonicSample;
    use crate::time::test_support::TestClock;
    use std::sync::Condvar;

    struct DefaultWriterHooks;
    impl WriterHooks for DefaultWriterHooks {
        fn before(&self, _: WriterBoundary, _: &StepBound) -> Result<()> {
            Ok(())
        }
    }
    pub(in crate::runtime) fn default_writer_hooks() -> Arc<dyn WriterHooks> {
        Arc::new(DefaultWriterHooks)
    }

    fn index(boundary: WriterBoundary) -> usize {
        match boundary {
            WriterBoundary::Receive => 0,
            WriterBoundary::Persist => 1,
            WriterBoundary::Flush => 2,
        }
    }

    #[derive(Default)]
    struct HookState {
        paused: [bool; 3],
        calls: [u64; 3],
        busy_call: [Option<u64>; 3],
        busy: [bool; 3],
        database_wait: Option<mpsc::Sender<()>>,
    }
    #[derive(Default)]
    pub(crate) struct Hooks {
        state: Mutex<HookState>,
        changed: Condvar,
    }
    impl Hooks {
        pub(super) fn observe_database_wait(&self) -> mpsc::Receiver<()> {
            let (sender, receiver) = mpsc::channel();
            self.state.lock().unwrap().database_wait = Some(sender);
            receiver
        }
        pub(crate) fn pause(&self, boundary: WriterBoundary) {
            self.state.lock().unwrap().paused[index(boundary)] = true;
        }
        pub(crate) fn release_for_cleanup(&self) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.paused = [false; 3];
            state.busy = [false; 3];
            drop(state);
            self.changed.notify_all();
        }
        pub(crate) fn calls(&self, boundary: WriterBoundary) -> u64 {
            self.state.lock().unwrap().calls[index(boundary)]
        }
        pub(crate) fn busy_on_call(&self, boundary: WriterBoundary, call: u64) {
            self.state.lock().unwrap().busy_call[index(boundary)] = Some(call);
        }
        pub(crate) fn busy(&self, boundary: WriterBoundary) {
            self.state.lock().unwrap().busy[index(boundary)] = true;
        }
        pub(crate) fn wait(&self, boundary: WriterBoundary, count: u64) {
            let slot = index(boundary);
            let until = deadline();
            let mut state = self.state.lock().unwrap();
            while state.calls[slot] < count {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let calls = state.calls;
                    drop(state);
                    panic!("worker boundary {slot} was not reached; calls={calls:?}");
                }
                state = self.changed.wait_timeout(state, remaining).unwrap().0;
            }
        }
    }
    const PAUSE_SLICE: Duration = Duration::from_millis(10);
    impl WriterHooks for Hooks {
        fn before(&self, boundary: WriterBoundary, bound: &StepBound) -> Result<()> {
            let slot = index(boundary);
            let mut state = self.state.lock().unwrap();
            state.calls[slot] = state.calls[slot].checked_add(1).unwrap();
            if matches!(boundary, WriterBoundary::Persist)
                && let Some(sender) = state.database_wait.take()
            {
                crate::db::test_support::DATABASE_BUSY.with(|hook| {
                    let notify = Box::new(move || sender.send(()).unwrap());
                    assert!(hook.replace(Some(notify)).is_none());
                });
            }
            self.changed.notify_all();
            while state.paused[slot] {
                bound.check()?;
                state = self.changed.wait_timeout(state, PAUSE_SLICE).unwrap().0;
            }
            if state.busy[slot] || state.busy_call[slot] == Some(state.calls[slot]) {
                return Err(CafleetError::DatabaseBusy(
                    "fixture writer boundary busy".into(),
                ));
            }
            Ok(())
        }
    }
    pub(crate) struct Release(pub(crate) Arc<Hooks>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release_for_cleanup();
        }
    }

    /// A [`TestClock`] as a background worker sees it: the same virtual time, but its sleeps
    /// yield instead of advancing, so only the test moves time. A sleep on a panicking thread
    /// advances the clock, so an unwinding writer still reaches its shutdown deadline.
    pub(crate) struct YieldingClock(pub(crate) Arc<TestClock>);

    impl Clock for YieldingClock {
        fn now(&self) -> Instant {
            self.0.now()
        }
        fn wall_now(&self) -> jiff::Timestamp {
            self.0.wall_now()
        }
        fn monotonic_sample(&self) -> Result<MonotonicSample> {
            self.0.monotonic_sample()
        }
        fn sleep(&self, duration: Duration) {
            if std::thread::panicking() {
                self.0.advance(duration);
            } else {
                std::thread::yield_now();
            }
        }
        fn shutdown_unit(&self) -> Duration {
            self.0.shutdown_unit()
        }
        fn kind(&self) -> ClockKind {
            ClockKind::Deterministic
        }
    }

    pub(crate) fn start_on(
        fixture: &WriterFixture,
        hooks: Arc<Hooks>,
        clock: &Arc<TestClock>,
    ) -> EventWriter {
        start_with_clock(fixture, hooks, Arc::new(YieldingClock(clock.clone())))
    }

    pub(crate) fn start(fixture: &WriterFixture, hooks: Arc<Hooks>) -> EventWriter {
        start_with_clock(fixture, hooks, Arc::new(crate::time::SystemClock))
    }

    fn start_with_clock(
        fixture: &WriterFixture,
        hooks: Arc<Hooks>,
        clock: Arc<dyn Clock>,
    ) -> EventWriter {
        EventWriter::start_with_hooks(
            format!("sqlite:///{}", fixture.fixture.conn.path().unwrap()),
            fixture.fixture.run.clone(),
            fixture.lock.clone(),
            clock,
            hooks,
            RunnerDiagnostics::default(),
        )
        .unwrap()
    }

    pub(crate) fn yield_until(condition: impl FnMut() -> bool) {
        yield_until_within(Duration::from_secs(10), condition);
    }

    pub(crate) fn yield_until_within(budget: Duration, mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + budget;
        while !condition() {
            assert!(
                Instant::now() < until,
                "bounded worker condition did not complete"
            );
            std::thread::yield_now();
        }
    }

    pub(crate) fn wait_until(condition: impl FnMut() -> bool) {
        wait_until_within(Duration::from_secs(2), condition);
    }
    pub(crate) fn wait_until_within(budget: Duration, mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + budget;
        while !condition() {
            assert!(
                Instant::now() < until,
                "bounded worker condition did not complete"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    pub(crate) fn committed(fixture: &WriterFixture) -> i64 {
        fixture
            .fixture
            .conn
            .query_row(
                "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1",
                [fixture.fixture.run.run_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    pub(crate) struct WriterFixture {
        pub(crate) fixture: Fixture,
        pub(crate) artifacts: RunArtifacts,
        pub(crate) lock: Arc<RunLock>,
    }
    impl WriterFixture {
        pub(crate) fn new() -> Self {
            let mut fixture = Fixture::new();
            let artifacts = fixture.artifacts();
            let lock = Arc::new(
                RunLock::acquire(&fixture.conn, &fixture.run.owner())
                    .unwrap()
                    .unwrap(),
            );
            lock.transfer_to_runner(
                &mut fixture.conn,
                &fixture.run.owner(),
                ProcessIdentity::current().unwrap(),
            )
            .unwrap();
            fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            Self {
                fixture,
                artifacts,
                lock,
            }
        }
        pub(crate) fn start(&self) -> Result<EventWriter> {
            EventWriter::start(
                format!("sqlite:///{}", self.fixture.conn.path().unwrap()),
                self.fixture.run.clone(),
                self.lock.clone(),
                std::sync::Arc::new(crate::time::SystemClock),
                RunnerDiagnostics::default(),
            )
        }
    }

    pub(crate) fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }

    pub(crate) fn transition(fixture: &WriterFixture, sequence: i64) -> ObservedTransition {
        let run = &fixture.fixture.run;
        let evidence =
            storage::run_evidence(run, "runner-lifecycle", u64::try_from(sequence).unwrap())
                .unwrap();
        ObservedTransition {
            run_id: run.run_id,
            event_seq: sequence,
            episode_seq: None,
            kind: RuntimeEventKind::RunnerDegraded,
            classification: None,
            observed_at: "2026-10-26T16:40:00.000000+00:00".into(),
            evidence_json: evidence,
            close_reason: None,
            cause_json: Some(serde_json::json!({"kind":"observer_error"})),
        }
    }
}
