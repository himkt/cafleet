use crate::broker::runtime as storage;
use crate::broker::runtime::InteractionClass;
use crate::broker::runtime::InteractionCloseReason;
use crate::broker::runtime::ObservedTransition;
use crate::broker::runtime::OwnerKind;
use crate::broker::runtime::RunRecord;
use crate::broker::runtime::RunStatus;
use crate::broker::runtime::RuntimeCauseKind;
use crate::broker::runtime::RuntimeEventKind;
use crate::broker::stored_enum;
use crate::coding_agent::AnswerMatch;
use crate::coding_agent::Detector;
use crate::coding_agent::detector::ComposerInspection;
use crate::coding_agent::geometry::LiveComposer;
#[cfg(test)]
use crate::coding_agent::test_support::BehaviorOverride;
use crate::runtime::*;
use std::time::Duration;
use std::time::Instant;

pub(crate) struct ObservationMoment {
    pub(crate) monotonic: Instant,
    pub(crate) observed_at: String,
}
impl ObservationMoment {
    pub(crate) fn sample(clock: &dyn crate::time::Clock) -> Self {
        Self {
            monotonic: clock.now(),
            observed_at: clock.wall_stamp(),
        }
    }
}
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObservationPhase {
    ChildOutput,
    QuietTimer,
    Resize,
    ShutdownDrain,
}
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObservationOperation {
    Parser,
    Detector,
}
#[cfg(test)]
pub(crate) trait ObservationHooks: Send + Sync {
    fn before(&self, site: ObservationPhase, operation: ObservationOperation) -> Result<()>;
}
stored_enum!(ObservationFailure, "observation.diagnostic", {
    Parser => "parser_unavailable",
    Detector => "detector_unavailable",
    Sink => "sink_unavailable",
});
#[derive(Debug)]
pub(crate) struct ObservationStatus {
    pub(crate) visibility: Visibility,
    pub(crate) eligibility: InputEligibility,
    pub(crate) next_deadline: Option<Instant>,
    pub(crate) retained_transition: bool,
    pub(crate) retained_draft: bool,
    pub(crate) gap_count: u64,
    pub(crate) diagnostic: Option<String>,
}
struct PendingEpisodeUpdate {
    update: EpisodeUpdate,
    next_draft: usize,
    materialized: Option<storage::ObservedTransition>,
}
struct PendingGap {
    started_at: String,
    count: u64,
    reason: ObservationFailure,
}
struct PendingExit {
    exit: ChildExit,
    at: String,
    screen_seq: u64,
}
pub(crate) struct ObservationController {
    run: RunRecord,
    detector: Detector,
    composer_minimum: (u16, u16),
    tracker: EpisodeTracker,
    next_event_seq: i64,
    pending: Option<PendingEpisodeUpdate>,
    gap: Option<PendingGap>,
    gap_count: u64,
    terminal_fenced: bool,
    terminal_observation_loss: u64,
    diagnostic: Option<String>,
    visibility: Visibility,
    eligibility: InputEligibility,
    composer_inspection: Option<ComposerInspection>,
    /// The `(rows, cols)` of the latest observed screen.
    pane_size: Option<(u16, u16)>,
    next_deadline: Option<Instant>,
    started: bool,
    exit: Option<PendingExit>,
    exit_recorded: Option<ChildExit>,
    last_time: Option<Instant>,
    last_output: Option<u64>,
    request_generation: u64,
    request_generation_failed: bool,
    synchronized_output: bool,
    current_request: Option<ObservedRequest>,
    current_continuation: Option<ObservedContinuation>,
    transit_request: Option<ObservedRequest>,
    request_region: Option<RequestRegion>,
    current_classification: Option<storage::InteractionClass>,
    unplanned_question_episode: Option<i64>,
    pending_error: Option<CafleetError>,
    delivery_results: std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>,
    diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    #[cfg(test)]
    observation_hooks: Option<std::sync::Arc<dyn ObservationHooks>>,
}
struct RequestRegion {
    top: usize,
    rows: Vec<String>,
}
impl RequestRegion {
    fn of(screen: &ScreenSnapshot, top: u16, bottom: u16) -> Self {
        let top = usize::from(top);
        Self {
            top,
            rows: screen
                .view()
                .rows(0, screen.cols)
                .skip(top)
                .take(usize::from(bottom) - top)
                .collect(),
        }
    }
    fn in_transit(&self, screen: &ScreenSnapshot, rule: &str) -> bool {
        let mut rows = screen.view().rows(0, screen.cols).skip(self.top);
        self.rows.iter().all(|old| {
            rows.next().is_some_and(|new| {
                old == &new || crate::coding_agent::auto_check_marker_erased(rule, old, &new)
            })
        })
    }
}
#[derive(Clone)]
pub(crate) struct ObservedRequest {
    pub(super) request_generation: u64,
    pub(super) answer_matches: Vec<AnswerMatch>,
    pub(super) episode_seq: i64,
    pub(super) classification: storage::InteractionClass,
    pub(super) request_rule_id: String,
    pub(super) semantic: SemanticFingerprint,
    pub(super) choices: Vec<String>,
    pub(super) focus: String,
    pub(super) output_seq: u64,
}
impl ObservedRequest {
    pub(super) fn same_request(&self, other: &Self) -> bool {
        self.episode_seq == other.episode_seq
            && self.classification == other.classification
            && self.request_rule_id == other.request_rule_id
            && self.semantic == other.semantic
            && self.choices == other.choices
            && self.focus == other.focus
            && self.answer_matches.len() == other.answer_matches.len()
            && self
                .answer_matches
                .iter()
                .zip(&other.answer_matches)
                .all(|(a, b)| a.same_request(b))
    }
}
#[derive(Clone)]
pub(crate) struct ObservedContinuation {
    pub(super) request_generation: u64,
    pub(super) episode_seq: i64,
    pub(super) rule_id: String,
    pub(super) request_rule_id: String,
    pub(super) output_seq: u64,
    fingerprint: SemanticFingerprint,
}
impl ObservedContinuation {
    pub(super) fn same_screen(&self, other: &Self) -> bool {
        self.episode_seq == other.episode_seq
            && self.rule_id == other.rule_id
            && self.request_rule_id == other.request_rule_id
            && self.fingerprint == other.fingerprint
    }
}
pub(crate) struct OrderedObservation<'a> {
    controller: &'a mut ObservationController,
    writer: &'a EventWriter,
    clock: &'a dyn crate::time::Clock,
    #[cfg(test)]
    phase: ObservationPhase,
}
impl ScreenObserver for OrderedObservation<'_> {
    fn input_health(&self) -> ObservationHealth {
        self.controller.health(self.writer)
    }
    fn observe(&mut self, screen: &ScreenSnapshot) -> Result<()> {
        self.controller.observe_screen(
            screen,
            self.writer,
            self.clock,
            #[cfg(test)]
            self.phase,
        )
    }
    fn parser_failure(&mut self) -> Result<()> {
        self.controller
            .observer_failed(ObservationFailure::Parser, self.clock)
    }
}
impl ObservationController {
    pub(crate) fn new(
        run: &RunRecord,
        #[cfg(test)] behavior: Option<&BehaviorOverride>,
    ) -> Result<Self> {
        ensure(
            run.run_id > 0
                && run.owner_epoch > 0
                && run.owner_kind == OwnerKind::Runner
                && run.status == RunStatus::Starting
                && run.child_pid.is_none()
                && run.child_start_identity.is_none()
                && run.started_at.is_none()
                && run.ended_at.is_none()
                && run.recovery_origin_status.is_none(),
            "observation controller requires a fresh starting run",
        )?;
        let backend = crate::coding_agent::coding_agent(&run.backend)
            .ok_or_else(|| error("unknown observer backend"))?;
        let detector = Detector::new(backend, run.native_version.as_deref());
        #[cfg(test)]
        let detector = if let Some(behavior) = behavior {
            detector.with_test_behavior(behavior.clone())
        } else {
            detector
        };
        Ok(Self {
            run: run.clone(),
            composer_minimum: detector.composer_minimum(),
            detector,
            tracker: EpisodeTracker::new(run.run_id)?,
            next_event_seq: 1,
            pending: None,
            gap: None,
            gap_count: 0,
            terminal_fenced: false,
            terminal_observation_loss: 0,
            diagnostic: None,
            visibility: Visibility::Unknown,
            eligibility: InputEligibility::Hold(GateReason::Unknown),
            composer_inspection: None,
            pane_size: None,
            next_deadline: None,
            started: false,
            exit: None,
            exit_recorded: None,
            last_time: None,
            last_output: None,
            request_generation: 0,
            request_generation_failed: false,
            synchronized_output: false,
            current_request: None,
            current_continuation: None,
            transit_request: None,
            request_region: None,
            current_classification: None,
            unplanned_question_episode: None,
            pending_error: None,
            delivery_results: std::sync::Mutex::default(),
            diagnostics: crate::runtime::diagnostics::RunnerDiagnostics::default(),
            #[cfg(test)]
            observation_hooks: None,
        })
    }
    /// Records gap openings into the runner's shared diagnostics buffer, which the event writer
    /// flushes; until called, they go to a buffer of this controller alone.
    pub(crate) fn share_diagnostics(
        &mut self,
        diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    ) {
        self.diagnostics = diagnostics;
    }
    /// Queues a deferred input's first result for publication on the next poll, once per input.
    pub(crate) fn publish_delivery_result(&self, record: serde_json::Value) {
        let mut queue = self
            .delivery_results
            .lock()
            .expect("delivery result queue is never poisoned");
        if queue.iter().all(|queued| {
            queued["input_id"] != record["input_id"]
                || queued["blocked_by_input_id"] != record["blocked_by_input_id"]
                || queued["kind"] != record["kind"]
        }) {
            queue.push_back(record);
        }
    }
    pub(crate) fn publish_delivery_stalled(&self, record: serde_json::Value) {
        self.publish_delivery_result(record);
    }
    pub(crate) fn current_request(&self) -> Option<&ObservedRequest> {
        self.current_request
            .as_ref()
            .filter(|_| !self.synchronized_output)
    }
    pub(super) fn current_continuation(&self) -> Option<&ObservedContinuation> {
        self.current_continuation
            .as_ref()
            .filter(|_| !self.synchronized_output)
    }
    pub(super) fn gap_count(&self) -> u64 {
        self.gap_count
    }
    pub(super) fn active_episode_seq(&self) -> Option<i64> {
        self.tracker.active_episode().map(|(sequence, _)| sequence)
    }
    pub(super) fn request_generation(&self) -> u64 {
        self.request_generation
    }
    pub(super) fn current_evidence(&self) -> Option<&Value> {
        self.tracker.current_evidence()
    }
    pub(super) fn current_classification(&self) -> Option<storage::InteractionClass> {
        self.current_classification
    }
    /// The episode of the current, completely matched question whose rule has no answer plan.
    pub(super) fn unplanned_question_episode(&self) -> Option<i64> {
        self.unplanned_question_episode
    }
    fn invalidate_request(&mut self) -> Result<()> {
        self.current_request = None;
        self.current_continuation = None;
        self.transit_request = None;
        self.request_region = None;
        match self.request_generation.checked_add(1) {
            Some(next) if !self.request_generation_failed => {
                self.request_generation = next;
                Ok(())
            }
            _ => {
                self.request_generation_failed = true;
                Err(error("permission request generation exhausted"))
            }
        }
    }
    fn update_request(
        &mut self,
        screen: &ScreenSnapshot,
        observed: &ScreenObservation,
    ) -> Result<()> {
        ensure(
            !self.request_generation_failed,
            "permission request generation exhausted",
        )?;
        self.current_classification = match observed.kind {
            ObservationKind::Interaction(class) => Some(class),
            _ => None,
        };
        self.synchronized_output = screen.view().synchronized_output();
        if self.synchronized_output {
            self.unplanned_question_episode = None;
            return Ok(());
        }
        let mut unplanned_question_episode = None;
        let next = (|| -> Result<Option<ObservedRequest>> {
            if !matches!(
                observed.kind,
                ObservationKind::Interaction(
                    storage::InteractionClass::PermissionRequest
                        | storage::InteractionClass::Question
                )
            ) || observed.match_evidence != MatchEvidence::Complete
                || self.eligibility != InputEligibility::Hold(GateReason::Interaction)
            {
                return Ok(None);
            }
            let Some((episode_seq, classification)) = self.tracker.active_episode() else {
                return Ok(None);
            };
            let plans = self.detector.answer_plans(&observed.rule_id);
            if plans.is_empty() && classification == storage::InteractionClass::Question {
                unplanned_question_episode = Some(episode_seq);
            }
            let answer_matches = self.detector.match_answers(screen, observed, &plans)?;
            let Some(first) = answer_matches.first() else {
                return Ok(None);
            };
            Ok(Some(ObservedRequest {
                request_generation: self.request_generation,
                episode_seq,
                classification,
                request_rule_id: observed.rule_id.clone(),
                semantic: first.semantic().clone(),
                choices: first.choices().to_vec(),
                focus: first.focus().to_owned(),
                output_seq: first.output_seq(),
                answer_matches,
            }))
        })()?;
        self.unplanned_question_episode = unplanned_question_episode;
        let mut continuation = self
            .tracker
            .active_episode()
            .filter(|_| next.is_none() && self.tracker.continues_active(observed))
            .map(|(episode_seq, _)| ObservedContinuation {
                request_generation: self.request_generation,
                episode_seq,
                rule_id: observed.rule_id.clone(),
                request_rule_id: observed
                    .continues_rule_id
                    .clone()
                    .expect("linked continuation"),
                output_seq: observed.output_seq,
                fingerprint: observed
                    .fingerprint
                    .clone()
                    .expect("continuation fingerprint"),
            });
        if next.is_none() && continuation.is_none() && self.cursor_transit(screen, observed) {
            if let Some(request) = self.current_request.take() {
                self.transit_request = Some(request);
            }
            return Ok(());
        }
        let resumed = self.transit_request.take();
        let same = match (
            (
                self.current_request.as_ref().or(resumed.as_ref()),
                self.current_continuation.as_ref(),
            ),
            (next.as_ref(), continuation.as_ref()),
        ) {
            ((Some(old), None), (Some(new), None)) => old.same_request(new),
            ((None, Some(old)), (None, Some(new))) => old.same_screen(new),
            ((None, None), (None, None)) => true,
            _ => false,
        };
        if !same {
            self.invalidate_request()?;
            if next.is_some() {
                let region = observed
                    .matched_region
                    .as_ref()
                    .expect("a complete permission match has its live region");
                self.request_region = Some(RequestRegion::of(screen, region.top, region.bottom));
            }
        }
        self.current_request = next.map(|mut request| {
            request.request_generation = self.request_generation;
            request
        });
        if let Some(continuation) = &mut continuation {
            continuation.request_generation = self.request_generation;
        }
        self.current_continuation = continuation;
        Ok(())
    }
    fn cursor_transit(&self, screen: &ScreenSnapshot, observed: &ScreenObservation) -> bool {
        let Some(request) = self
            .current_request
            .as_ref()
            .or(self.transit_request.as_ref())
        else {
            return false;
        };
        !observed.verified_noninteraction
            && !matches!(observed.kind, ObservationKind::Interaction(_))
            && self
                .pending
                .as_ref()
                .is_none_or(|pending| pending.update.transitions.is_empty())
            && self
                .request_region
                .as_ref()
                .is_some_and(|region| region.in_transit(screen, &request.request_rule_id))
    }
    fn moment(&mut self, clock: &dyn crate::time::Clock) -> Result<ObservationMoment> {
        let now = ObservationMoment::sample(clock);
        ensure(
            self.last_time.is_none_or(|old| now.monotonic >= old),
            "observation clock regressed",
        )?;
        self.last_time = Some(now.monotonic);
        Ok(now)
    }
    fn validate_output(&mut self, screen: &ScreenSnapshot) -> Result<()> {
        ensure(
            self.last_output.is_none_or(|old| screen.screen_seq >= old),
            "observation output sequence regressed",
        )?;
        self.last_output = Some(screen.screen_seq);
        Ok(())
    }
    fn lifecycle(
        &self,
        kind: RuntimeEventKind,
        cause: Value,
        at: &str,
        screen_seq: u64,
    ) -> Result<TransitionDraft> {
        let evidence = storage::run_evidence(&self.run, "runner-lifecycle", screen_seq)?;
        Ok(TransitionDraft {
            run_id: self.run.run_id,
            episode_seq: None,
            kind,
            classification: None,
            observed_at: at.into(),
            evidence_json: evidence,
            close_reason: None,
            cause_json: Some(cause),
        })
    }
    fn retain(&mut self, update: EpisodeUpdate) -> Result<()> {
        ensure(
            self.pending.is_none() && update.transitions.len() <= 2,
            "one bounded observation update required",
        )?;
        self.visibility = update.visibility;
        self.eligibility = update.eligibility;
        self.next_deadline = update.next_deadline;
        if !update.transitions.is_empty() {
            self.pending = Some(PendingEpisodeUpdate {
                update,
                next_draft: 0,
                materialized: None,
            });
        }
        Ok(())
    }
    fn update(&self, transitions: Vec<TransitionDraft>) -> EpisodeUpdate {
        EpisodeUpdate {
            transitions,
            next_deadline: self.next_deadline,
            ..EpisodeUpdate::new(self.visibility, self.eligibility)
        }
    }
    fn gap(&mut self, reason: ObservationFailure, now: &ObservationMoment) -> Result<()> {
        self.invalidate_request()?;
        self.current_classification = None;
        self.unplanned_question_episode = None;
        self.gap_count = self
            .gap_count
            .checked_add(1)
            .ok_or_else(|| error("observation gap count overflow"))?;
        self.diagnostic = Some(reason.as_str().into());
        self.visibility = Visibility::Unknown;
        self.eligibility = InputEligibility::Hold(GateReason::Gap);
        self.composer_inspection = None;
        self.next_deadline = None;
        if self.terminal_fenced {
            self.terminal_observation_loss = self
                .terminal_observation_loss
                .checked_add(1)
                .ok_or_else(|| error("terminal observation loss overflow"))?;
            return Ok(());
        }
        if self.gap.is_none() {
            self.diagnostics.record(
                storage::RunnerDiagnosticSource::Observation,
                &format!("observation gap opened: {}", reason.as_str()),
                &now.observed_at,
            );
        }
        let gap = self.gap.get_or_insert_with(|| PendingGap {
            started_at: now.observed_at.clone(),
            count: 0,
            reason,
        });
        gap.count = gap
            .count
            .checked_add(1)
            .ok_or_else(|| error("gap interval count overflow"))?;
        self.tracker.reset_observation()?;
        Ok(())
    }
    fn delivery_pressure(
        &mut self,
        reason: ObservationFailure,
        now: &ObservationMoment,
    ) -> Result<()> {
        if self.terminal_fenced {
            self.eligibility = InputEligibility::Hold(GateReason::Gap);
            self.next_deadline = None;
            Ok(())
        } else {
            self.gap(reason, now)
        }
    }
    fn route(&mut self, writer: &EventWriter, now: &ObservationMoment) -> Result<()> {
        while let Some(pending) = &mut self.pending {
            if pending.next_draft < pending.update.transitions.len() {
                if pending.materialized.is_none() {
                    pending.materialized = Some(materialize(
                        &pending.update.transitions[pending.next_draft],
                        self.next_event_seq,
                    )?);
                }
                let value = pending.materialized.take().expect("materialized original");
                match writer.try_submit(value) {
                    Ok(()) => {
                        pending.next_draft += 1;
                        self.next_event_seq += 1;
                    }
                    Err(retained) if retained.reason == RetainReason::EvidenceInvalid => {
                        assert!(
                            !storage::is_event_rejection(&retained.transition),
                            "a rejection event always carries valid run evidence"
                        );
                        let screen_seq = self
                            .last_output
                            .expect("an evidence refusal follows a validated screen");
                        self.diagnostics.record(
                            storage::RunnerDiagnosticSource::EventWriter,
                            &format!(
                                "event writer rejected {} event {}: {}",
                                retained.transition.kind.as_str(),
                                retained.transition.event_seq,
                                retained.cause.message()
                            ),
                            &now.observed_at,
                        );
                        let replacement = storage::event_rejected_transition(
                            &self.run,
                            &retained.transition,
                            screen_seq,
                            &retained.cause,
                            &now.observed_at,
                        )?;
                        self.pending
                            .as_mut()
                            .expect("the routed update is pending")
                            .materialized = Some(replacement);
                    }
                    Err(retained) => {
                        pending.materialized = Some(retained.transition);
                        self.pending_error = Some(retained.cause);
                        self.delivery_pressure(ObservationFailure::Sink, now)?;
                        return Ok(());
                    }
                }
            } else {
                self.pending = None;
                self.pending_error = None;
            }
        }
        Ok(())
    }
    pub(crate) fn started(&mut self, run: &RunRecord) -> Result<()> {
        ensure(
            !self.started
                && run.owner() == self.run.owner()
                && run.launch_nonce == self.run.launch_nonce
                && run.database_identity_json == self.run.database_identity_json
                && run.backend == self.run.backend
                && run.native_version == self.run.native_version
                && run.status == RunStatus::Running
                && run.child_pid.is_some()
                && run.child_start_identity.is_some()
                && run.started_at.is_some(),
            "started requires matching committed native child",
        )?;
        self.started = true;
        self.run = run.clone();
        Ok(())
    }
    pub(crate) fn observer<'a>(
        &'a mut self,
        writer: &'a EventWriter,
        clock: &'a dyn crate::time::Clock,
    ) -> OrderedObservation<'a> {
        OrderedObservation {
            controller: self,
            writer,
            clock,
            #[cfg(test)]
            phase: ObservationPhase::ChildOutput,
        }
    }
    #[cfg(test)]
    pub(crate) fn observer_for<'a>(
        &'a mut self,
        writer: &'a EventWriter,
        clock: &'a dyn crate::time::Clock,
        phase: ObservationPhase,
    ) -> OrderedObservation<'a> {
        OrderedObservation {
            controller: self,
            writer,
            clock,
            phase,
        }
    }
    fn observation(
        &mut self,
        screen: &ScreenSnapshot,
        now: &ObservationMoment,
        #[cfg(test)] phase: ObservationPhase,
    ) -> Result<Option<ComposerInspection>> {
        #[cfg(test)]
        {
            let failed = self
                .observation_hooks
                .as_ref()
                .is_some_and(|hooks| hooks.before(phase, ObservationOperation::Detector).is_err());
            if failed {
                self.gap(ObservationFailure::Detector, now)?;
                return Ok(None);
            }
        }
        match self.detector.inspect_member_admission(screen) {
            Ok(value) => Ok(Some(value)),
            Err(_) => {
                self.gap(ObservationFailure::Detector, now)?;
                Ok(None)
            }
        }
    }
    fn observe_screen(
        &mut self,
        screen: &ScreenSnapshot,
        writer: &EventWriter,
        clock: &dyn crate::time::Clock,
        #[cfg(test)] phase: ObservationPhase,
    ) -> Result<()> {
        let now = self.moment(clock)?;
        self.validate_output(screen)?;
        self.note_pane_size(screen, &now);
        if !self.started || self.exit_recorded.is_some() {
            return Ok(());
        }
        if self.pending.is_some() || self.gap.is_some() || writer.status().diagnostic.is_some() {
            self.gap(ObservationFailure::Sink, &now)?;
            return Ok(());
        }
        let Some(observed) = self.observation(
            screen,
            &now,
            #[cfg(test)]
            phase,
        )?
        else {
            return Ok(());
        };
        self.apply(screen, observed, writer, &now)
    }
    fn apply(
        &mut self,
        screen: &ScreenSnapshot,
        inspection: ComposerInspection,
        writer: &EventWriter,
        now: &ObservationMoment,
    ) -> Result<()> {
        let observed = &inspection.observation;
        let update = self
            .tracker
            .observe(observed, now.monotonic, &now.observed_at)?;
        self.retain(update)?;
        if self.eligibility == InputEligibility::Hold(GateReason::Unknown)
            && observed.kind == crate::coding_agent::ObservationKind::Unknown
            && self.below_minimum()
        {
            self.eligibility = InputEligibility::Hold(GateReason::Geometry);
        }
        self.update_request(screen, observed)?;
        self.composer_inspection = Some(inspection);
        self.route(writer, now)
    }
    /// No retained transition, unsaved gap or degraded writer holds new observation work back.
    fn quiet(&self, writer: &EventWriter) -> bool {
        self.pending.is_none() && self.gap.is_none() && !writer.status().diagnostic.is_some()
    }
    pub(crate) fn poll(
        &mut self,
        current: &ScreenSnapshot,
        writer: &EventWriter,
        clock: &dyn crate::time::Clock,
    ) -> Result<ObservationStatus> {
        self.poll_at(
            current,
            writer,
            clock,
            #[cfg(test)]
            ObservationPhase::QuietTimer,
        )
    }
    #[cfg(test)]
    pub(crate) fn poll_for(
        &mut self,
        current: &ScreenSnapshot,
        writer: &EventWriter,
        clock: &dyn crate::time::Clock,
        phase: ObservationPhase,
    ) -> Result<ObservationStatus> {
        self.poll_at(current, writer, clock, phase)
    }
    fn poll_at(
        &mut self,
        current: &ScreenSnapshot,
        writer: &EventWriter,
        clock: &dyn crate::time::Clock,
        #[cfg(test)] phase: ObservationPhase,
    ) -> Result<ObservationStatus> {
        let now = self.moment(clock)?;
        self.validate_output(current)?;
        self.note_pane_size(current, &now);
        if !self.terminal_fenced && writer.status().diagnostic.is_some() && self.gap.is_none() {
            self.gap(ObservationFailure::Sink, &now)?;
        }
        self.route(writer, &now)?;
        if self.pending.is_some() {
            return Ok(self.status());
        }
        if self.gap.is_some() && !writer.status().diagnostic.is_some() {
            let gap = self.gap.take().expect("gap present");
            let cause = |kind: RuntimeCauseKind| serde_json::json!({"kind":kind.as_str(),"gap_count":gap.count,"gap_started_at":gap.started_at,"gap_ended_at":if kind==RuntimeCauseKind::StorageRecovered{Some(&now.observed_at)}else{None}});
            let first = self.lifecycle(
                RuntimeEventKind::RunnerDegraded,
                cause(
                    if matches!(
                        gap.reason,
                        ObservationFailure::Parser | ObservationFailure::Detector
                    ) {
                        RuntimeCauseKind::ObserverError
                    } else {
                        RuntimeCauseKind::StoragePressure
                    },
                ),
                &gap.started_at,
                current.screen_seq,
            )?;
            let last = self.lifecycle(
                RuntimeEventKind::RunnerDegraded,
                cause(RuntimeCauseKind::StorageRecovered),
                &now.observed_at,
                current.screen_seq,
            )?;
            self.retain(self.update(vec![first, last]))?;
            self.route(writer, &now)?;
            if self.pending.is_none() {
                self.diagnostic = None;
                self.next_deadline = Some(now.monotonic);
            }
        }
        if self.quiet(writer)
            && !self.tracker.finished
            && let Some(exit) = &self.exit
        {
            let closure = self.tracker.finish(&exit.at)?;
            self.retain(closure)?;
            self.route(writer, &now)?;
        }
        if self.started
            && !self.terminal_fenced
            && self.quiet(writer)
            && let Some(record) = self
                .delivery_results
                .get_mut()
                .expect("delivery result queue is never poisoned")
                .pop_front()
        {
            let kind = RuntimeEventKind::try_from(
                record["kind"]
                    .as_str()
                    .expect("a delivery record names its event kind"),
            )?;
            ensure(
                matches!(
                    kind,
                    RuntimeEventKind::InputDeliveryResult | RuntimeEventKind::InputDeliveryStalled
                ),
                "delivery publication requires a delivery event",
            )?;
            let value = self.lifecycle(kind, record, &now.observed_at, current.screen_seq)?;
            self.retain(self.update(vec![value]))?;
            self.route(writer, &now)?;
        }
        if self.quiet(writer)
            && self
                .delivery_results
                .get_mut()
                .expect("delivery result queue is never poisoned")
                .is_empty()
            && let Some(exit) = self.exit.take()
        {
            self.terminal_fenced = true;
            let transition = self.lifecycle(
                RuntimeEventKind::RunnerExited,
                exit.exit.cause(),
                &exit.at,
                exit.screen_seq,
            )?;
            self.retain(self.update(vec![transition]))?;
            self.route(writer, &now)?;
        }
        if self.started
            && self.exit_recorded.is_none()
            && self.quiet(writer)
            && self.next_deadline.is_some_and(|at| now.monotonic >= at)
        {
            let Some(value) = self.observation(
                current,
                &now,
                #[cfg(test)]
                phase,
            )?
            else {
                return Ok(self.status());
            };
            self.apply(current, value, writer, &now)?;
        }
        Ok(self.status())
    }
    pub(crate) fn child_exited(
        &mut self,
        exit: ChildExit,
        current: &ScreenSnapshot,
        writer: &EventWriter,
        clock: &dyn crate::time::Clock,
    ) -> Result<()> {
        if let Some(old) = self.exit_recorded {
            ensure(old == exit, "native exit identity changed")?;
        } else {
            let now = self.moment(clock)?;
            self.invalidate_request()?;
            self.exit_recorded = Some(exit);
            self.exit = Some(PendingExit {
                exit,
                at: now.observed_at,
                screen_seq: current.screen_seq,
            });
        }
        self.poll(current, writer, clock).map(|_| ())
    }
    pub(crate) fn observer_failed(
        &mut self,
        reason: ObservationFailure,
        clock: &dyn crate::time::Clock,
    ) -> Result<()> {
        let now = self.moment(clock)?;
        self.gap(reason, &now)
    }
    pub(crate) fn pending_error(&self) -> Option<&CafleetError> {
        self.pending_error.as_ref()
    }
    pub(crate) fn pending_transition_count(&self) -> u64 {
        self.pending
            .as_ref()
            .map_or(0, |p| p.update.transitions.len() - p.next_draft) as u64
    }
    pub(crate) fn unsaved_gap_count(&self) -> u64 {
        self.gap
            .as_ref()
            .map_or(0, |gap| gap.count)
            .checked_add(self.terminal_observation_loss)
            .expect("unsaved observation count overflow")
    }
    pub(crate) fn has_pending(&self) -> bool {
        let status = self.status();
        status.retained_draft || self.exit.is_some() || self.gap.is_some()
    }
    pub(crate) fn composer_inspection(&self) -> Option<&ComposerInspection> {
        self.composer_inspection.as_ref().filter(|inspection| {
            self.started
                && self.exit_recorded.is_none()
                && self.pending.is_none()
                && self.gap.is_none()
                && self.diagnostic.is_none()
                && self.last_output == Some(inspection.observation.output_seq)
        })
    }

    pub(crate) fn live_composer(&self) -> Option<&LiveComposer> {
        (self.eligibility == InputEligibility::ComposerEmpty)
            .then(|| self.composer_inspection()?.live_composer())
            .flatten()
    }

    pub(crate) fn require_visible_literal(&self) -> bool {
        self.eligibility == InputEligibility::ComposerEmpty
            && self
                .composer_inspection()
                .is_some_and(ComposerInspection::require_visible_literal)
    }
    /// Whether the latest observation is below the backend's measured composer minimum.
    pub(crate) fn below_minimum(&self) -> bool {
        self.pane_geometry()
            .is_some_and(|geometry| geometry.below_minimum)
    }
    /// Compare the current pane size with the measured minimum after the first observation.
    fn pane_geometry(&self) -> Option<PaneGeometry> {
        let (min_rows, min_columns) = self.composer_minimum;
        let (rows, columns) = self.pane_size.filter(|_| self.started)?;
        Some(PaneGeometry {
            rows,
            columns,
            min_rows,
            min_columns,
            below_minimum: rows < min_rows || columns < min_columns,
        })
    }
    /// Records the screen's size, diagnosing the moment the pane turns below the minimum.
    fn note_pane_size(&mut self, screen: &ScreenSnapshot, now: &ObservationMoment) {
        let was_below = self.below_minimum();
        self.pane_size = Some((screen.rows, screen.cols));
        if let Some(geometry) = self
            .pane_geometry()
            .filter(|geometry| geometry.below_minimum)
            && !was_below
        {
            self.diagnostics.record(
                storage::RunnerDiagnosticSource::Observation,
                &format!(
                    "observation: pane {}x{} below the {} minimum {}x{}",
                    geometry.rows,
                    geometry.columns,
                    self.run.backend,
                    geometry.min_rows,
                    geometry.min_columns
                ),
                &now.observed_at,
            );
        }
    }
    pub(crate) fn status(&self) -> ObservationStatus {
        ObservationStatus {
            visibility: self.visibility,
            eligibility: self.eligibility,
            next_deadline: self.next_deadline,
            retained_transition: self
                .pending
                .as_ref()
                .is_some_and(|p| p.materialized.is_some()),
            retained_draft: self
                .pending
                .as_ref()
                .is_some_and(|p| p.next_draft < p.update.transitions.len()),
            gap_count: self.gap_count,
            diagnostic: self.diagnostic.clone(),
        }
    }
    pub(crate) fn health(&self, writer: &EventWriter) -> ObservationHealth {
        let observer = self.status();
        let state = writer.status();
        let pending = self.pending_transition_count();
        let degraded =
            state.diagnostic.is_some() || self.gap.is_some() || observer.diagnostic.is_some();
        let mut eligibility = observer.eligibility;
        if degraded || pending + state.pending_count > 0 {
            eligibility = InputEligibility::Hold(GateReason::Gap);
        }
        ObservationHealth {
            visibility: observer.visibility,
            eligibility,
            pending_count: pending + state.pending_count,
            gap_count: observer
                .gap_count
                .checked_add(state.gap_count)
                .expect("health gap count overflow"),
            degraded,
            diagnostic: if state.diagnostic.is_some() {
                Some("sink_unavailable".into())
            } else {
                observer.diagnostic
            },
            writer_diagnostic: state.diagnostic.as_deref().map(storage::diagnostic_text),
            gap_open_since: self.gap.as_ref().map(|gap| gap.started_at.clone()),
            geometry: self.pane_geometry(),
        }
    }
    #[cfg(test)]
    pub(crate) fn set_observation_hooks(
        &mut self,
        hooks: std::sync::Arc<dyn ObservationHooks>,
    ) -> Result<()> {
        ensure(
            !self.started && self.observation_hooks.is_none(),
            "observation hooks install once before start",
        )?;
        self.observation_hooks = Some(hooks);
        Ok(())
    }
}

stored_enum!(Visibility, "observation.visibility", {
    Visible => "visible",
    Obscured => "obscured",
    NotVisible => "not_visible",
    Unknown => "unknown",
});
stored_enum!(GateReason, "observation.eligibility", {
    Candidate => "candidate",
    Interaction => "interaction",
    Unknown => "unknown",
    Geometry => "geometry",
    ObserverUnavailable => "observer_unavailable",
    Gap => "gap",
});
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) enum InputEligibility {
    ComposerEmpty,
    Hold(GateReason),
}
impl TryFrom<String> for InputEligibility {
    type Error = CafleetError;

    fn try_from(value: String) -> Result<Self> {
        if value == "composer_empty" {
            return Ok(Self::ComposerEmpty);
        }
        let reason = value
            .strip_prefix("hold:")
            .ok_or_else(|| error("invalid observation eligibility"))?;
        Ok(Self::Hold(GateReason::try_from(reason)?))
    }
}
impl From<InputEligibility> for String {
    fn from(eligibility: InputEligibility) -> Self {
        match eligibility {
            InputEligibility::ComposerEmpty => "composer_empty".to_owned(),
            InputEligibility::Hold(reason) => format!("hold:{}", reason.as_str()),
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TransitionDraft {
    pub(crate) run_id: i64,
    pub(crate) episode_seq: Option<i64>,
    pub(crate) kind: RuntimeEventKind,
    pub(crate) classification: Option<InteractionClass>,
    pub(crate) observed_at: String,
    pub(crate) evidence_json: Value,
    pub(crate) close_reason: Option<InteractionCloseReason>,
    pub(crate) cause_json: Option<Value>,
}
#[derive(Debug)]
pub(crate) struct EpisodeUpdate {
    pub(crate) visibility: Visibility,
    pub(crate) eligibility: InputEligibility,
    pub(crate) transitions: Vec<TransitionDraft>,
    pub(crate) next_deadline: Option<Instant>,
}
impl EpisodeUpdate {
    pub(crate) fn new(visibility: Visibility, eligibility: InputEligibility) -> Self {
        Self {
            visibility,
            eligibility,
            transitions: Vec::new(),
            next_deadline: None,
        }
    }
}
fn earliest(deadline: &mut Option<Instant>, until: Instant) {
    *deadline = Some(deadline.map_or(until, |old| old.min(until)));
}
struct Candidate {
    fingerprint: SemanticFingerprint,
    since: Instant,
}
impl Candidate {
    /// When `fingerprint` was first seen, restarting the candidate when the fingerprint changes.
    fn since(slot: &mut Option<Self>, fingerprint: &SemanticFingerprint, now: Instant) -> Instant {
        match slot {
            Some(candidate) if &candidate.fingerprint == fingerprint => candidate.since,
            _ => {
                *slot = Some(Self {
                    fingerprint: fingerprint.clone(),
                    since: now,
                });
                now
            }
        }
    }
}
struct Active {
    sequence: i64,
    class: InteractionClass,
    live_rule_id: String,
    fingerprint: SemanticFingerprint,
    evidence: Value,
}
pub(crate) struct EpisodeTracker {
    run_id: i64,
    next_episode: Option<i64>,
    active: Option<Active>,
    candidate: Option<Candidate>,
    boundary: Option<Instant>,
    last_output: Option<u64>,
    last_time: Option<Instant>,
    finished: bool,
    current_evidence: Option<Value>,
}
const CANDIDATE_SETTLE: Duration = Duration::from_millis(100);
const BOUNDARY_SETTLE: Duration = Duration::from_millis(250);

/// Whether `settle` has passed since `since`; otherwise schedules that instant as a deadline.
fn settled(
    now: Instant,
    since: Instant,
    settle: Duration,
    next_deadline: &mut Option<Instant>,
) -> bool {
    if now.saturating_duration_since(since) >= settle {
        return true;
    }
    earliest(next_deadline, since + settle);
    false
}
fn wall_time(value: &str) -> Result<()> {
    let parsed = crate::time::parse_rfc3339(value)
        .map_err(|_| error("observation requires RFC3339 UTC time"))?;
    ensure(parsed.offset_seconds == 0, "observation requires UTC time")
}
impl EpisodeTracker {
    pub(crate) fn new(run_id: i64) -> Result<Self> {
        ensure(run_id > 0, "positive run identity required")?;
        Ok(Self {
            run_id,
            next_episode: Some(1),
            active: None,
            candidate: None,
            boundary: None,
            last_output: None,
            last_time: None,
            finished: false,
            current_evidence: None,
        })
    }
    pub(crate) fn active_episode(&self) -> Option<(i64, InteractionClass)> {
        self.active
            .as_ref()
            .map(|active| (active.sequence, active.class))
    }
    pub(super) fn current_evidence(&self) -> Option<&Value> {
        self.current_evidence.as_ref()
    }
    pub(super) fn continues_active(&self, value: &ScreenObservation) -> bool {
        value.kind == ObservationKind::PermissionContinuation
            && value.match_evidence == MatchEvidence::Complete
            && self.active.as_ref().is_some_and(|active| {
                active.class == InteractionClass::PermissionRequest
                    && value.continues_rule_id.as_ref() == Some(&active.live_rule_id)
            })
    }
    fn draft(
        &self,
        kind: RuntimeEventKind,
        episode: Option<(i64, InteractionClass)>,
        evidence: Value,
        reason: Option<InteractionCloseReason>,
        at: &str,
    ) -> TransitionDraft {
        TransitionDraft {
            run_id: self.run_id,
            episode_seq: episode.map(|p| p.0),
            classification: episode.map(|p| p.1),
            kind,
            observed_at: at.into(),
            evidence_json: evidence,
            close_reason: reason,
            cause_json: None,
        }
    }
    fn close(
        &mut self,
        reason: InteractionCloseReason,
        evidence: Option<&Value>,
        at: &str,
    ) -> Option<TransitionDraft> {
        let active = self.active.take()?;
        Some(self.draft(
            RuntimeEventKind::InteractionClosed,
            Some((active.sequence, active.class)),
            evidence.cloned().unwrap_or(active.evidence),
            Some(reason),
            at,
        ))
    }
    fn open(
        &mut self,
        value: &ScreenObservation,
        class: InteractionClass,
        evidence: Value,
        at: &str,
    ) -> Result<TransitionDraft> {
        let sequence = self
            .next_episode
            .ok_or_else(|| error("episode sequence exhausted"))?;
        self.next_episode = sequence.checked_add(1);
        let draft = self.draft(
            RuntimeEventKind::InteractionOpened,
            Some((sequence, class)),
            evidence.clone(),
            None,
            at,
        );
        self.active = Some(Active {
            sequence,
            class,
            live_rule_id: value.rule_id.clone(),
            fingerprint: value
                .fingerprint
                .clone()
                .ok_or_else(|| error("interaction fingerprint required"))?,
            evidence,
        });
        self.candidate = None;
        Ok(draft)
    }
    pub(crate) fn observe(
        &mut self,
        value: &ScreenObservation,
        now: Instant,
        at: &str,
    ) -> Result<EpisodeUpdate> {
        ensure(!self.finished, "closed tracker accepts no observations")?;
        wall_time(at)?;
        ensure(
            self.last_output.is_none_or(|old| value.output_seq >= old),
            "observation output sequence regressed",
        )?;
        ensure(
            self.last_time.is_none_or(|old| now >= old),
            "monotonic observation time regressed",
        )?;
        let evidence = value.evidence()?;
        self.current_evidence = Some(evidence.clone());
        if matches!(value.kind, ObservationKind::Interaction(_)) {
            ensure(
                value.fingerprint.is_some(),
                "semantic observation requires fingerprint",
            )?;
        }
        self.last_output = Some(value.output_seq);
        self.last_time = Some(now);
        let mut update = EpisodeUpdate::new(
            Visibility::Unknown,
            InputEligibility::Hold(GateReason::Unknown),
        );
        if let ObservationKind::Interaction(class) = value.kind {
            self.clear_boundaries();
            update.visibility = Visibility::Visible;
            let fingerprint = value
                .fingerprint
                .as_ref()
                .expect("validated semantic fingerprint");
            if let Some(active) = self
                .active
                .as_mut()
                .filter(|active| &active.fingerprint == fingerprint)
            {
                if class == InteractionClass::PermissionRequest
                    && value.match_evidence == MatchEvidence::Complete
                {
                    active.live_rule_id.clone_from(&value.rule_id);
                }
                self.candidate = None;
                update.eligibility = InputEligibility::Hold(GateReason::Interaction);
            } else {
                let since = Candidate::since(&mut self.candidate, fingerprint, now);
                if settled(now, since, CANDIDATE_SETTLE, &mut update.next_deadline) {
                    if let Some(closed) = self.close(InteractionCloseReason::Superseded, None, at) {
                        update.transitions.push(closed);
                    }
                    update
                        .transitions
                        .push(self.open(value, class, evidence, at)?);
                    update.eligibility = InputEligibility::Hold(GateReason::Interaction);
                } else {
                    update.eligibility = InputEligibility::Hold(GateReason::Candidate);
                }
            }
            return Ok(update);
        }
        if self.continues_active(value) {
            self.candidate = None;
            self.clear_boundaries();
            update.visibility = Visibility::Visible;
            update.eligibility = InputEligibility::Hold(GateReason::Interaction);
            return Ok(update);
        }
        self.candidate = None;
        if value.verified_noninteraction {
            if self.active.is_some() {
                let since = *self.boundary.get_or_insert(now);
                if settled(now, since, BOUNDARY_SETTLE, &mut update.next_deadline) {
                    if let Some(closed) =
                        self.close(InteractionCloseReason::NotVisible, Some(&evidence), at)
                    {
                        update.transitions.push(closed);
                    }
                    self.boundary = None;
                }
            }
        } else {
            self.boundary = None;
        }
        update.visibility = if self.active.is_some() {
            Visibility::Obscured
        } else {
            Visibility::NotVisible
        };
        update.eligibility = match value.kind {
            ObservationKind::ComposerEmpty if self.active.is_some() => {
                InputEligibility::Hold(GateReason::Interaction)
            }
            ObservationKind::ComposerEmpty if value.match_evidence == MatchEvidence::Complete => {
                InputEligibility::ComposerEmpty
            }
            _ => InputEligibility::Hold(if self.active.is_some() {
                GateReason::Interaction
            } else {
                GateReason::Unknown
            }),
        };
        Ok(update)
    }
    pub(crate) fn reset_observation(&mut self) -> Result<()> {
        self.current_evidence = None;
        self.candidate = None;
        self.clear_boundaries();
        Ok(())
    }
    fn clear_boundaries(&mut self) {
        self.boundary = None;
    }
    pub(crate) fn finish(&mut self, at: &str) -> Result<EpisodeUpdate> {
        wall_time(at)?;
        let transitions = self
            .close(InteractionCloseReason::ProcessExited, None, at)
            .into_iter()
            .collect();
        self.finished = true;
        self.candidate = None;
        Ok(EpisodeUpdate {
            transitions,
            ..EpisodeUpdate::new(
                Visibility::NotVisible,
                InputEligibility::Hold(GateReason::ObserverUnavailable),
            )
        })
    }
}
/// `draft` as event `sequence`; the commit transaction accepts only the run's next sequence.
pub(crate) fn materialize(draft: &TransitionDraft, sequence: i64) -> Result<ObservedTransition> {
    ensure(
        draft.run_id > 0
            && sequence > 0
            && draft.episode_seq.is_some() == draft.classification.is_some()
            && draft.episode_seq.is_none_or(|seq| seq > 0),
        "valid transition identity required",
    )?;
    wall_time(&draft.observed_at)?;
    Ok(ObservedTransition {
        run_id: draft.run_id,
        event_seq: sequence,
        episode_seq: draft.episode_seq,
        kind: draft.kind,
        classification: draft.classification,
        observed_at: draft.observed_at.clone(),
        evidence_json: draft.evidence_json.clone(),
        close_reason: draft.close_reason,
        cause_json: draft.cause_json.clone(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ObservationHealth {
    pub(crate) visibility: Visibility,
    pub(crate) eligibility: InputEligibility,
    pub(crate) degraded: bool,
    pub(crate) diagnostic: Option<String>,
    pub(crate) writer_diagnostic: Option<String>,
    pub(crate) pending_count: u64,
    pub(crate) gap_count: u64,
    pub(crate) gap_open_since: Option<String>,
    pub(crate) geometry: Option<PaneGeometry>,
}

/// The live pane size against the backend's composer minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PaneGeometry {
    pub(crate) rows: u16,
    pub(crate) columns: u16,
    pub(crate) min_rows: u16,
    pub(crate) min_columns: u16,
    pub(crate) below_minimum: bool,
}

impl ObservationHealth {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure(
            self.pending_count <= 130,
            "health pending count exceeds capacity",
        )?;
        ensure(
            serde_json::to_vec(self).map_err(io_error)?.len() <= 2048,
            "health observation exceeds encoded limit",
        )?;
        if let Some(text) = &self.writer_diagnostic {
            ensure(
                self.degraded && storage::is_diagnostic_text(text),
                "invalid health writer diagnostic",
            )?;
        }
        if let Some(started) = &self.gap_open_since {
            ensure(
                self.degraded && self.eligibility == InputEligibility::Hold(GateReason::Gap),
                "health gap start outside a degraded gap hold",
            )?;
            wall_time(started)?;
        }
        if let Some(code) = &self.diagnostic {
            ensure(
                ObservationFailure::try_from(code.as_str()).is_ok(),
                "invalid health diagnostic",
            )?;
        }
        ensure(
            !self.degraded || self.diagnostic.is_some(),
            "degraded health omits its diagnostic",
        )?;
        if let Some(geometry) = &self.geometry {
            ensure(
                geometry.below_minimum
                    == (geometry.rows < geometry.min_rows
                        || geometry.columns < geometry.min_columns),
                "health geometry below_minimum conflicts with its sizes",
            )?;
        }
        if self.eligibility == InputEligibility::ComposerEmpty {
            ensure(
                self.visibility == Visibility::NotVisible
                    && !self.degraded
                    && self.pending_count == 0,
                "health composer proof conflicts with held state",
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) mod controller {
        use crate::time::test_support::TestClock;
        use std::time::Instant;

        pub(crate) fn fixture_clock() -> TestClock {
            let origin = "2026-10-26T16:40:00.000000+00:00".parse().unwrap();
            TestClock::starting_at(Instant::now()).with_wall_origin(origin)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::controller::fixture_clock;
    use super::*;
    use crate::coding_agent::CodingAgent;
    use crate::coding_agent::detector::test_support::{
        lines, replay_as_captured, screen_of, terminal,
    };
    use crate::coding_agent::test_support::{
        PermissionScenario, SYNTHETIC_VERSION, gated_fixture_form, gated_reason_dialog,
    };
    use crate::runtime::service::test_support::observation_services::kinds;
    use crate::runtime::service::test_support::scenario::Runner;
    use crate::runtime::test_support::Fixture;
    use crate::runtime::writer::test_support::{Hooks, Release, WriterFixture, start, yield_until};
    use crate::time::{Clock, test_support::TestClock};
    use GateReason::{Candidate, Gap, Interaction, Unknown};
    use InputEligibility::{ComposerEmpty, Hold};
    use InteractionClass::{PermissionRequest, Question};
    use InteractionCloseReason::{NotVisible, Superseded};
    use RuntimeEventKind::{InteractionClosed, InteractionOpened};
    use serde_json::json;
    use std::sync::Arc;

    const IDLE: &str = "codex-0.177.3-composer-259-tmux-member-clear-120";
    const TIP: &str = "claude-2.1.337-bash-command-pattern-tmux-130";

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn detector(scenario: PermissionScenario) -> Detector {
        Detector::new(CodingAgent::Codex, Some(SYNTHETIC_VERSION))
            .with_test_behavior(BehaviorOverride::permission(scenario))
    }

    fn form(scenario: PermissionScenario, rows: &[String]) -> ScreenObservation {
        detector(scenario)
            .observe(&terminal(rows, 80, false).snapshot())
            .unwrap()
    }

    fn captured(id: &str) -> ScreenObservation {
        Detector::new(CodingAgent::Claude, Some("2.1.322"))
            .observe(&replay_as_captured(id, |_| {}, None))
            .unwrap()
    }

    struct Episodes {
        tracker: EpisodeTracker,
        clock: TestClock,
    }

    impl Episodes {
        fn new() -> Self {
            Self {
                tracker: EpisodeTracker::new(1).unwrap(),
                clock: fixture_clock(),
            }
        }

        fn frame_at(millis: u64, screen: &ScreenObservation) -> ScreenObservation {
            let mut frame = screen.clone();
            frame.output_seq = millis + 1;
            frame.raw_evidence["screen_seq"] = json!(frame.output_seq);
            frame
        }

        fn at(&mut self, millis: u64, screen: &ScreenObservation) -> EpisodeUpdate {
            self.clock.set_elapsed(ms(millis));
            self.tracker
                .observe(
                    &Self::frame_at(millis, screen),
                    self.clock.now(),
                    &self.clock.wall_stamp(),
                )
                .unwrap()
        }

        fn quiet(&mut self, millis: u64, screen: &ScreenObservation) -> EpisodeUpdate {
            let update = self.at(millis, screen);
            assert!(update.transitions.is_empty(), "{millis} ms: {update:?}");
            update
        }

        fn open(&mut self, millis: u64, screen: &ScreenObservation) -> TransitionDraft {
            assert_eq!(self.quiet(millis, screen).eligibility, Hold(Candidate));
            let update = self.at(millis + 100, screen);
            let [opened]: [TransitionDraft; 1] = update.transitions.try_into().unwrap();
            assert_eq!(opened.kind, InteractionOpened);
            opened
        }
    }

    #[test]
    fn continuation_requires_an_active_matching_request() {
        let detector = detector(PermissionScenario::Gated);
        let request = gated_fixture_form("write disposable.txt", "deny");
        let dialog = detector
            .observe(&screen_of(&gated_reason_dialog(None)))
            .unwrap();
        assert_eq!(dialog.kind, ObservationKind::PermissionContinuation);
        let mut episodes = Episodes::new();
        assert_eq!(episodes.quiet(0, &dialog).eligibility, Hold(Unknown));
        assert_eq!(episodes.tracker.active_episode(), None);
        episodes.open(100, &detector.observe(&screen_of(&request)).unwrap());
        episodes.quiet(250, &dialog);
        let continued = episodes.quiet(600, &dialog);
        assert_eq!(continued.visibility, Visibility::Visible);
        assert_eq!(continued.eligibility, Hold(Interaction));
        let active = episodes.tracker.active_episode();
        assert_eq!(active, Some((1, PermissionRequest)));
    }

    #[test]
    fn interrupted_candidates_and_verified_idle_restart_their_stability_windows() {
        let request = form(PermissionScenario::RequestOnly, &lines("write one"));
        let other = form(PermissionScenario::RequestOnly, &lines("write two"));
        let unknown = detector(PermissionScenario::RequestOnly)
            .observe(&screen_of(b"working"))
            .unwrap();
        let idle = captured("claude-2.1.322-ask-single-closed-tmux-120-1");
        let mut episodes = Episodes::new();
        let start = episodes.clock.now();
        let candidate = episodes.quiet(0, &request);
        assert_eq!(candidate.eligibility, Hold(Candidate));
        assert_eq!(candidate.next_deadline, Some(start + ms(100)));
        episodes.tracker.reset_observation().unwrap();
        let restart = episodes.quiet(100, &request);
        assert_eq!(restart.next_deadline, Some(start + ms(200)));
        episodes.quiet(150, &other);
        episodes.quiet(200, &request);
        assert_eq!(episodes.quiet(299, &request).eligibility, Hold(Candidate));
        let [opened]: [TransitionDraft; 1] =
            episodes.at(300, &request).transitions.try_into().unwrap();
        assert_eq!(opened.kind, InteractionOpened);
        assert_eq!(opened.episode_seq, Some(1));
        episodes.quiet(400, &idle);
        episodes.quiet(500, &unknown);
        let restart = episodes.quiet(650, &idle);
        assert_eq!(restart.next_deadline, Some(start + ms(900)));
        episodes.tracker.reset_observation().unwrap();
        episodes.quiet(900, &idle);
        let held = episodes.quiet(1149, &idle);
        assert_eq!(held.visibility, Visibility::Obscured);
        assert_eq!(held.eligibility, Hold(Interaction));
        let boundary = episodes.at(1150, &idle);
        assert_eq!(boundary.eligibility, ComposerEmpty);
        let [closed]: [TransitionDraft; 1] = boundary.transitions.try_into().unwrap();
        assert_eq!(closed.kind, InteractionClosed);
        assert_eq!(closed.close_reason, Some(NotVisible));
        assert_eq!(closed.episode_seq, opened.episode_seq);
        assert_eq!(episodes.open(1200, &request).episode_seq, Some(2));
    }

    #[test]
    fn stable_class_or_choice_changes_supersede_the_previous_episode() {
        use PermissionScenario::{QuestionWithPermissionLayout, RequestOnly, VariableChoices};
        let mut rows = lines("write disposable.txt");
        let request = form(RequestOnly, &rows);
        let question = form(QuestionWithPermissionLayout, &rows);
        rows[2] = "> Allow this request".into();
        let cases = [
            ("class", question, Question),
            ("choice", form(VariableChoices, &rows), PermissionRequest),
        ];
        for (name, changed, class) in cases {
            let mut episodes = Episodes::new();
            episodes.open(0, &request);
            episodes.quiet(150, &changed);
            episodes.quiet(200, &request);
            episodes.quiet(250, &changed);
            episodes.quiet(349, &changed);
            let update = episodes.at(350, &changed);
            let [close, open] = update.transitions.as_slice() else {
                panic!("{name}: {update:?}")
            };
            assert_eq!(close.kind, InteractionClosed, "{name}");
            assert_eq!(close.close_reason, Some(Superseded), "{name}");
            assert_eq!(close.episode_seq, Some(1), "{name}");
            assert_eq!(open.kind, InteractionOpened, "{name}");
            assert_eq!(open.episode_seq, Some(2), "{name}");
            assert_eq!(open.classification, Some(class), "{name}");
        }
    }

    #[test]
    fn opening_evidence_and_digest_exclude_private_screen_fields() {
        let secret = |text: &str| {
            let mut rows = lines(text);
            rows[2] = format!("> Allow {text}");
            rows[3] = format!("  Deny {text}");
            form(PermissionScenario::VariableChoices, &rows)
        };
        let mut episodes = Episodes::new();
        let mut value = secret("canary-one");
        let other = secret("canary-two");
        assert!(value.fingerprint != other.fingerprint);
        let opened = episodes.open(0, &value);
        let opening_frame = Episodes::frame_at(100, &value);
        assert_eq!(
            opened.evidence_json,
            storage::metadata_evidence(&opening_frame.raw_evidence).unwrap()
        );
        for field in ["operation", "choices", "excerpt"] {
            let raw = value.raw_evidence[field].to_string();
            assert!(raw.contains("canary-one"), "{field}");
            assert!(opened.evidence_json[field].is_null(), "{field}");
        }
        let event = materialize(&opened, 1).unwrap();
        let encoded = serde_json::to_string(&event).unwrap();
        assert!(!encoded.contains("canary-one"));
        assert!(opened.evidence_json["evidence_digest"].is_string());
        let second = Episodes::new().open(0, &other);
        assert_eq!(opened.evidence_json, second.evidence_json);
        value.raw_evidence["excerpt"] = json!("new detail");
        episodes.quiet(200, &value);
        assert_eq!(episodes.quiet(300, &value).visibility, Visibility::Visible);
    }

    #[test]
    fn claude_review_keeps_the_same_question_open_until_idle() {
        let tab = captured("claude-2.1.322-ask-tabs-tmux-120-1");
        let review = captured("claude-2.1.322-ask-review-tmux-120-2");
        let idle = captured("claude-2.1.322-ask-single-closed-tmux-120-1");
        let mut episodes = Episodes::new();
        let opened = episodes.open(0, &tab);
        assert_eq!(opened.classification, Some(Question));
        assert_eq!(opened.evidence_json["rule_id"], "claude-ask-user-question");
        assert_eq!(review.rule_id, "claude-ask-user-question-review");
        episodes.quiet(200, &review);
        assert_eq!(episodes.quiet(300, &review).visibility, Visibility::Visible);
        assert_eq!(episodes.tracker.active_episode(), Some((1, Question)));
        episodes.quiet(400, &idle);
        let [closed]: [TransitionDraft; 1] =
            episodes.at(650, &idle).transitions.try_into().unwrap();
        assert_eq!(closed.kind, InteractionClosed);
        assert_eq!(closed.episode_seq, opened.episode_seq);
        assert_eq!(closed.close_reason, Some(NotVisible));
    }

    mod live {
        use super::*;
        use crate::runtime::service::test_support::ServiceFixture;
        use crate::runtime::service::test_support::injected_failures::*;
        use crate::runtime::service::test_support::observation_services::{
            count, health, synthetic, wait_until,
        };
        use std::io::Write;

        fn quiet(fixture: &mut ServiceFixture, form: &str) -> u64 {
            write!(fixture.master, "{form}\r").unwrap();
            fixture.read_until(&format!("Operation: write {form}.txt"));
            let sequence = health(fixture)["output_seq"].as_u64().unwrap();
            wait_until(|| count(fixture, "interaction_opened") == 1);
            sequence
        }

        #[test]
        fn service_links_a_quiet_opening_and_closes_it_before_exit() {
            let mut fixture = ServiceFixture::configured(false, synthetic);
            fixture.start_running();
            let sequence = quiet(&mut fixture, "form-one");
            wait_until(|| {
                health(&mut fixture)["observation"]["pending_count"]
                    .as_u64()
                    .unwrap()
                    == 0
            });
            let after = health(&mut fixture);
            assert_eq!(after["output_seq"], sequence);
            assert_eq!(
                after
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                [
                    "identity",
                    "runner",
                    "child",
                    "output_seq",
                    "observation",
                    "message_delivery"
                ]
            );
            let observation = after["observation"].as_object().unwrap();
            assert_eq!(
                (
                    observation.keys().map(String::as_str).collect::<Vec<_>>(),
                    observation["eligibility"].as_str()
                ),
                (
                    vec![
                        "visibility",
                        "eligibility",
                        "degraded",
                        "diagnostic",
                        "writer_diagnostic",
                        "pending_count",
                        "gap_count",
                        "gap_open_since",
                        "geometry"
                    ],
                    Some("hold:interaction")
                ),
                "{after}"
            );
            assert_eq!(observation["visibility"], "visible");
            let run = fixture.fixture.run.run_id;
            fixture.finish();
            let db = &fixture.fixture.conn;
            assert_eq!(
                kinds(db, run),
                ["interaction_opened", "interaction_closed", "runner_exited"]
            );
            let opening = storage::get_event(db, 1).unwrap();
            let state = opening.event.notification_state;
            assert_eq!(state, storage::NotificationState::Inbox);
            let reason = opening.interaction.unwrap().close_reason;
            assert_eq!(reason, Some(InteractionCloseReason::ProcessExited));
        }

        #[test]
        fn runner_resize_detector_failure_keeps_actual_resized_service_and_native_child() {
            let mut fixture = ServiceFixture::configured(false, |fixture, spec| {
                configure(fixture, spec, DetectorFault::Resize)
            });
            let started = fixture.start_running();
            quiet(&mut fixture, "form-resize-failure");
            let sequence = health(&mut fixture)["output_seq"].as_u64().unwrap();
            arm(&fixture);
            assert!(fixture.process.as_ref().unwrap().matches().unwrap());
            fixture.resize(25, 90);
            assert_fired(&fixture, "Resize/Detector");
            let status = fixture.health();
            assert_eq!(status.child, Some(started.child));
            assert!(health(&mut fixture)["output_seq"].as_u64().unwrap() > sequence);
            assert_live_after_fault(&mut fixture, "detector_unavailable");
            assert_eq!(count(&fixture, "interaction_opened"), 1);
            assert_eq!(count(&fixture, "interaction_closed"), 0);
            fixture.finish();
            assert_private_cause_stays_local(&fixture);
        }
    }

    fn running(screen: &str) -> Runner {
        let mut runner = Runner::new(screen, None);
        runner.settle();
        runner
    }

    #[test]
    fn health_geometry_matches_the_live_size_and_serializes_in_order() {
        let runner = running(IDLE);
        let mut health = runner.controller.health(&runner.writer);
        health.validate().unwrap();
        let value = serde_json::to_value(&health).unwrap();
        let keys = value.as_object().unwrap().keys().collect::<Vec<_>>();
        assert_eq!(keys[keys.len() - 2..], ["gap_open_since", "geometry"]);
        let fields = value["geometry"].as_object().unwrap();
        let expected = [
            "rows",
            "columns",
            "min_rows",
            "min_columns",
            "below_minimum",
        ];
        assert_eq!(fields.keys().collect::<Vec<_>>(), expected);
        let geometry = health.geometry.as_mut().unwrap();
        assert_eq!(geometry.columns, runner.transport.snapshot().cols);
        geometry.below_minimum = !geometry.below_minimum;
        assert!(health.validate().is_err());
        assert_eq!(value["eligibility"], "composer_empty");
    }

    #[test]
    fn generation_exhaustion_fences_even_complete_permission_evidence() {
        let mut runner = running(TIP);
        runner.run_for(ms(110));
        let screen = runner.transport.snapshot();
        let controller = &mut runner.controller;
        let clock = runner.clock.as_ref();
        let writer = &runner.writer;
        assert!(controller.current_request().is_some());
        controller.request_generation = u64::MAX;
        let err = controller
            .observer_failed(ObservationFailure::Parser, clock)
            .unwrap_err();
        assert!(err.message().contains("generation exhausted"));
        assert!(controller.current_request().is_none());
        let observed = controller.detector.observe(&screen).unwrap();
        assert_eq!(observed.match_evidence, MatchEvidence::Complete);
        let err = controller
            .observer(writer, clock)
            .observe(&screen)
            .unwrap_err();
        assert!(err.message().contains("generation exhausted"));
        assert!(controller.current_request().is_none());
        clock.advance(ms(110));
        controller.poll(&screen, writer, clock).unwrap();
        assert_eq!(controller.request_generation(), u64::MAX);
        assert!(controller.current_request().is_none());
    }

    #[test]
    fn permission_inspection_observed_authority_has_no_debug_or_serialized_representation() {
        assert_not_impl!(ObservedRequest: std::fmt::Debug, serde::Serialize);
    }

    #[test]
    fn regressed_clock_and_output_sequence_fail_without_a_recoverable_gap() {
        let mut runner = running(IDLE);
        let mut screen = runner.transport.snapshot();
        let clock = runner.clock.as_ref();
        let controller = &mut runner.controller;
        let writer = &runner.writer;
        clock.advance(ms(1));
        let now = clock.elapsed();
        controller.poll(&screen, writer, clock).unwrap();
        clock.set_elapsed(now - ms(1));
        let err = controller.poll(&screen, writer, clock).unwrap_err();
        assert!(err.message().contains("clock regressed"));
        clock.set_elapsed(now);
        screen.screen_seq = 0;
        let err = controller
            .observer(writer, clock)
            .observe(&screen)
            .unwrap_err();
        assert!(err.message().contains("sequence regressed"));
        assert_eq!(controller.status().gap_count, 0);
        assert_eq!(controller.status().diagnostic, None);
    }

    fn queue_delivery(fixture: &mut Fixture, controller: &ObservationController) {
        let owner = fixture.run.owner();
        let input = storage::test_support::reserve_input(
            &mut fixture.conn,
            &owner,
            &storage::NewInput {
                operation_key: "prompt:short".into(),
                kind: storage::InputKind::Prompt,
                payload_digest: "d".repeat(64),
            },
        )
        .unwrap();
        let cause = storage::StopCause::ShortWrite;
        storage::record_input_uncertain(&mut fixture.conn, &owner, input.input_id, cause).unwrap();
        controller.publish_delivery_result(storage::input_delivery_result_cause(
            input.input_id,
            "unknown",
            Some(cause),
        ));
    }

    #[test]
    fn gap_recovery_publishes_queued_delivery_and_readmits_the_unchanged_editor() {
        let mut runner = running(IDLE);
        let seq = runner.transport.snapshot().screen_seq;
        assert_eq!(runner.eligibility(), ComposerEmpty);
        runner
            .controller
            .observer_failed(ObservationFailure::Parser, runner.clock.as_ref())
            .unwrap();
        let mut health = runner.controller.health(&runner.writer);
        assert_eq!(health.eligibility, Hold(Gap));
        assert_eq!(health.diagnostic.as_deref(), Some("parser_unavailable"));
        health.validate().unwrap();
        health.gap_open_since = Some("2026-10-26T16:40:00+01:00".into());
        assert!(health.validate().is_err());
        queue_delivery(&mut runner.fixture, &runner.controller);
        runner.settle();
        let degraded = "runner_degraded";
        let events = [degraded, degraded, "input_delivery_result"];
        assert_eq!(runner.event_kinds(), events);
        let gaps = runner.payloads("runner_degraded");
        assert_eq!(gaps[0]["cause"]["kind"], "observer_error");
        assert_eq!(gaps[1]["cause"]["kind"], "storage_recovered");
        assert_eq!(runner.transport.snapshot().screen_seq, seq);
        assert_eq!(runner.eligibility(), ComposerEmpty);
    }

    #[test]
    fn queued_stalls_are_deduplicated_per_blocker_before_persistence() {
        let runner = running(IDLE);
        let controller = &runner.controller;
        let blocked = |id: i64| {
            json!({
                "kind":"input_delivery_stalled", "input_id":null,
                "blocked_by_input_id":id, "waiting_since":runner.clock.wall_stamp()
            })
        };
        controller.publish_delivery_stalled(blocked(11));
        controller.publish_delivery_stalled(blocked(12));
        controller.publish_delivery_stalled(blocked(11));
        let queue = controller.delivery_results.lock().unwrap();
        assert_eq!(*queue, [blocked(11), blocked(12)]);
    }

    #[test]
    fn invalid_evidence_is_replaced_at_the_original_sequence_without_a_gap() {
        let mut runner = running(IDLE);
        let controller = &mut runner.controller;
        let stamp = runner.clock.wall_stamp();
        let seq = runner.transport.snapshot().screen_seq;
        let cause = json!({"kind":"observer_error"});
        let kind = RuntimeEventKind::RunnerDegraded;
        let mut forged = controller.lifecycle(kind, cause, &stamp, seq).unwrap();
        forged.evidence_json = json!({"forged":true});
        controller.retain(controller.update(vec![forged])).unwrap();
        runner.settle();
        assert_eq!(runner.event_kinds(), ["runner_degraded"]);
        let event = storage::get_event(&runner.fixture.conn, 1).unwrap().event;
        assert_eq!(event.event_seq, 1);
        let cause = &event.payload_json["cause"];
        assert_eq!(cause["kind"], "event_rejected");
        assert_eq!(cause["rejected_kind"], "runner_degraded");
        assert_eq!(cause["rejected_observed_at"], stamp);
        let evidence = &event.payload_json["evidence"];
        assert_eq!(evidence["screen_seq"], seq);
        assert_eq!(evidence["rule_id"], "runner-lifecycle");
        let health = runner.controller.health(&runner.writer);
        assert_eq!(health.gap_count, 0);
        assert!(!health.degraded);
    }

    fn prepared(hooks: Arc<Hooks>) -> (WriterFixture, ObservationController, EventWriter) {
        let mut db = WriterFixture::new();
        let fixture = &mut db.fixture;
        let id = fixture.run.run_id;
        let version = "UPDATE member_runs SET native_version=?1 WHERE run_id=?2";
        let params = rusqlite::params![SYNTHETIC_VERSION, id];
        fixture.conn.execute(version, params).unwrap();
        fixture.run = storage::get_run(&fixture.conn, id).unwrap();
        let behavior = BehaviorOverride::permission(PermissionScenario::RequestOnly);
        let controller = ObservationController::new(&fixture.run, Some(&behavior)).unwrap();
        let writer = start(&db, hooks);
        let fixture = &mut db.fixture;
        let running = "UPDATE member_runs SET status='running',child_pid=owner_pid,
                       child_start_identity=owner_start_identity,started_at=?1 WHERE run_id=?2";
        let params = rusqlite::params![fixture_clock().wall_stamp(), id];
        fixture.conn.execute(running, params).unwrap();
        fixture.run = storage::get_run(&fixture.conn, id).unwrap();
        (db, controller, writer)
    }

    #[test]
    fn startup_requires_matching_epoch_and_a_single_start() {
        let (db, mut controller, _writer) = prepared(Arc::default());
        let mut stale = db.fixture.run.clone();
        stale.owner_epoch += 1;
        let mut start = |run| controller.started(run);
        assert!(start(&stale).is_err());
        start(&db.fixture.run).unwrap();
        assert!(start(&db.fixture.run).is_err());
    }

    #[test]
    fn parser_reports_a_transient_candidate_before_the_same_read_clears_it() {
        struct Visits<'a>(OrderedObservation<'a>, Vec<InputEligibility>);
        impl ScreenObserver for Visits<'_> {
            fn input_health(&self) -> ObservationHealth {
                self.0.input_health()
            }
            fn parser_failure(&mut self) -> Result<()> {
                self.0.parser_failure()
            }
            fn observe(&mut self, screen: &ScreenSnapshot) -> Result<()> {
                self.0.observe(screen)?;
                self.1.push(self.0.input_health().eligibility);
                Ok(())
            }
        }
        let (db, mut controller, writer) = prepared(Arc::default());
        let mut terminal = TerminalState::new(TerminalSize { rows: 24, cols: 80 }).unwrap();
        let clock = fixture_clock();
        controller.started(&db.fixture.run).unwrap();
        let mut visits = Visits(controller.observer(&writer, &clock), Vec::new());
        let bytes = format!(
            "\x1b[19;1H{}\x1b[2J\x1b[Hworking",
            lines("write one").join("\r\n")
        );
        terminal
            .feed_observed(bytes.as_bytes(), &mut visits)
            .unwrap();
        assert!(visits.1.contains(&Hold(Candidate)));
        assert_eq!(visits.1.last(), Some(&Hold(Unknown)));
        clock.advance(ms(100));
        controller
            .poll(&terminal.snapshot(), &writer, &clock)
            .unwrap();
        assert_eq!(controller.next_event_seq, 1);
        assert!(!controller.has_pending());
    }

    fn stable_form(
        controller: &mut ObservationController,
        writer: &EventWriter,
        clock: &TestClock,
        index: u64,
    ) -> ScreenSnapshot {
        let operation = format!("write file-{index}");
        let mut screen = terminal(&lines(&operation), 80, false).snapshot();
        screen.screen_seq = index * 10 + 4;
        controller.observer(writer, clock).observe(&screen).unwrap();
        clock.advance(ms(100));
        controller.poll(&screen, writer, clock).unwrap();
        screen
    }

    #[test]
    fn delayed_exit_preserves_signal_order_and_time_and_fences_later_loss() {
        let hooks = Arc::new(Hooks::default());
        let (db, mut controller, writer) = prepared(hooks.clone());
        let clock = fixture_clock();
        controller.started(&db.fixture.run).unwrap();
        let screen = stable_form(&mut controller, &writer, &clock, 1);
        yield_until(|| writer.status().pending_count == 0);
        hooks.busy(WriterBoundary::Persist);
        let release = Release(hooks);
        clock.advance(ms(200));
        let stamp = clock.wall_stamp();
        controller
            .child_exited(ChildExit::Signal(15), &screen, &writer, &clock)
            .unwrap();
        yield_until(|| writer.status().diagnostic.is_some());
        clock.advance(ms(200));
        controller.poll(&screen, &writer, &clock).unwrap();
        let health = controller.health(&writer);
        assert_eq!(health.diagnostic.as_deref(), Some("sink_unavailable"));
        assert!(health.writer_diagnostic.is_some());
        health.validate().unwrap();
        drop(release);
        yield_until(|| writer.status().pending_count == 0);
        let events = || kinds(&db.fixture.conn, db.fixture.run.run_id);
        assert_eq!(
            events(),
            ["interaction_opened", "interaction_closed", "runner_exited"]
        );
        let exit = storage::get_event(&db.fixture.conn, 3).unwrap().event;
        assert_eq!(exit.observed_at, stamp);
        assert_eq!(exit.payload_json["cause"]["exit_signal"], 15);
        assert_eq!(controller.status().gap_count, 0);
        controller
            .observer_failed(ObservationFailure::Parser, &clock)
            .unwrap();
        controller.poll(&screen, &writer, &clock).unwrap();
        let health = controller.health(&writer);
        assert_eq!(health.eligibility, Hold(Gap));
        assert_eq!(health.gap_open_since, None);
        assert_eq!(controller.unsaved_gap_count(), 1);
        assert_eq!(health.pending_count, 0);
        assert_eq!(events().len(), 3);
    }

    #[test]
    fn full_channel_retries_both_original_supersession_events_in_order() {
        let hooks = Arc::new(Hooks::default());
        hooks.pause(WriterBoundary::Receive);
        let (mut db, mut controller, mut writer) = prepared(hooks.clone());
        let release = Release(hooks);
        let clock = fixture_clock();
        let mut screen = screen_of(b"");
        controller.started(&db.fixture.run).unwrap();
        queue_delivery(&mut db.fixture, &controller);
        controller.poll(&screen, &writer, &clock).unwrap();
        for index in 1..=32 {
            stable_form(&mut controller, &writer, &clock, index);
        }
        assert_eq!(writer.status().pending_count, 64);
        assert!(!controller.has_pending());
        screen = stable_form(&mut controller, &writer, &clock, 33);
        let stamp = clock.wall_stamp();
        let health = controller.health(&writer);
        health.validate().unwrap();
        assert_eq!(health.eligibility, Hold(Gap));
        assert_eq!(health.diagnostic.as_deref(), Some("sink_unavailable"));
        assert_eq!(health.gap_open_since.as_ref(), Some(&stamp));
        assert!(controller.status().retained_transition);
        assert_eq!(controller.pending_transition_count(), 2);
        clock.advance(ms(300));
        let mut later = screen_of(b"later output during the gap");
        later.screen_seq = screen.screen_seq + 1;
        controller
            .observer(&writer, &clock)
            .observe(&later)
            .unwrap();
        drop(release);
        yield_until(|| writer.status().pending_count == 0);
        controller.poll(&later, &writer, &clock).unwrap();
        assert!(!controller.has_pending());
        assert_eq!(
            writer.finish(Instant::now() + Duration::from_secs(10)),
            (0, 0)
        );
        for (seq, kind, episode) in [(65, InteractionClosed, 32), (66, InteractionOpened, 33)] {
            let view = storage::get_event(&db.fixture.conn, seq).unwrap();
            let event = view.event;
            assert_eq!(event.kind, kind, "{seq}");
            assert_eq!(event.event_seq, seq, "{seq}");
            assert_eq!(view.interaction.unwrap().episode_seq, episode, "{seq}");
            assert_eq!(event.observed_at, stamp, "{seq}");
            let evidence = &event.payload_json["evidence"];
            assert_eq!(evidence["screen_seq"], episode * 10 + 4, "{seq}");
            if kind == InteractionClosed {
                assert_eq!(event.payload_json["close_reason"], "superseded", "{seq}");
            }
        }
    }
}
