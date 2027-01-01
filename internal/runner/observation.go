package runner

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"math"
	"slices"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
)

type ObservationMoment struct {
	Monotonic  time.Time
	ObservedAt string
}

type ObservationFrame struct {
	View      detector.View
	OutputSeq uint64
}

type ObservationFailure string

const (
	ObservationParserFailure   ObservationFailure = "parser_unavailable"
	ObservationDetectorFailure ObservationFailure = "detector_unavailable"
	ObservationSinkFailure     ObservationFailure = "sink_unavailable"
)

func (failure ObservationFailure) Error() string { return string(failure) }

type TransitionDraft struct {
	RunID          int64
	EpisodeSeq     *int64
	Kind           broker.RuntimeEventKind
	Classification *broker.InteractionClass
	ObservedAt     string
	EvidenceJSON   json.RawMessage
	CloseReason    *broker.InteractionCloseReason
	CauseJSON      json.RawMessage
}

type EpisodeUpdate struct {
	Visibility, Eligibility string
	Transitions             []TransitionDraft
	NextDeadline            *time.Time
}

const (
	observationCandidateWindow = 100 * time.Millisecond
	observationIdleWindow      = 250 * time.Millisecond
)

type observationOrder struct {
	seen bool
	time time.Time
	seq  uint64
}

func (order observationOrder) check(seq uint64, moment ObservationMoment) error {
	if err := checkObservationWallTime(moment.ObservedAt); err != nil {
		return err
	}
	if order.seen && seq < order.seq {
		return errors.New("observation output sequence regressed")
	}
	if order.seen && moment.Monotonic.Before(order.time) {
		return errors.New("observation clock regressed")
	}
	return nil
}

func checkObservationWallTime(stamp string) error {
	parsed, err := clock.ParseRFC3339(stamp)
	if err != nil {
		return errors.New("observation requires RFC3339 UTC time")
	}
	if _, offset := parsed.Zone(); offset != 0 {
		return errors.New("observation requires UTC time")
	}
	return nil
}

type episodeIdentity struct {
	class             broker.InteractionClass
	family, operation string
	hasOperation      bool
	choices           []string
}

func observationIdentity(value detector.Observation) episodeIdentity {
	family := value.RuleID
	if family == "claude-ask-user-question-review" {
		family = "claude-ask-user-question"
	}
	identity := episodeIdentity{class: broker.InteractionClass(value.Kind), family: family, choices: slices.Clone(value.Choices)}
	if value.Operation != nil {
		identity.operation, identity.hasOperation = *value.Operation, true
	}
	return identity
}

func (identity episodeIdentity) same(other episodeIdentity) bool {
	return identity.class == other.class && identity.family == other.family && identity.operation == other.operation &&
		identity.hasOperation == other.hasOperation && slices.Equal(identity.choices, other.choices)
}

type observationCandidate struct {
	identity episodeIdentity
	deadline time.Time
}

type observationEpisode struct {
	identity episodeIdentity
	sequence int64
	rule     string
	evidence json.RawMessage
}

type EpisodeTracker struct {
	run       broker.RunRecord
	active    *observationEpisode
	candidate *observationCandidate
	idle      *time.Time
	order     observationOrder
	last      int64
	finished  bool
}

func NewEpisodeTracker(run broker.RunRecord) (*EpisodeTracker, error) {
	if run.RunID <= 0 {
		return nil, errors.New("positive run identity required")
	}
	if run.NativeVersion != nil {
		run.NativeVersion = new(*run.NativeVersion)
	}
	return &EpisodeTracker{run: run}, nil
}

func (tracker *EpisodeTracker) ActiveEpisode() (int64, broker.InteractionClass, bool) {
	if tracker.active == nil {
		return 0, "", false
	}
	return tracker.active.sequence, tracker.active.identity.class, true
}

func (tracker *EpisodeTracker) ResetObservation() {
	tracker.candidate, tracker.idle = nil, nil
}

func (tracker *EpisodeTracker) Observe(value detector.Observation, outputSeq uint64, moment ObservationMoment) (EpisodeUpdate, error) {
	if tracker.finished {
		return EpisodeUpdate{}, errors.New("closed tracker accepts no observations")
	}
	if err := tracker.order.check(outputSeq, moment); err != nil {
		return EpisodeUpdate{}, err
	}
	evidence, err := broker.RunEvidence(tracker.run, value.RuleID, outputSeq)
	if err != nil {
		return EpisodeUpdate{}, err
	}
	var update EpisodeUpdate
	switch value.Kind {
	case "permission_request", "question", "unknown_interaction":
		update, err = tracker.observeInteraction(value, moment, evidence)
		if err != nil {
			return EpisodeUpdate{}, err
		}
	default:
		if tracker.continues(value) {
			tracker.ResetObservation()
			update = EpisodeUpdate{Visibility: "visible", Eligibility: "hold:interaction"}
		} else {
			update = tracker.observeBoundary(value, moment, evidence)
		}
	}
	tracker.order = observationOrder{true, moment.Monotonic, outputSeq}
	return update, nil
}

func (tracker *EpisodeTracker) observeInteraction(value detector.Observation, moment ObservationMoment, evidence json.RawMessage) (EpisodeUpdate, error) {
	identity := observationIdentity(value)
	update := EpisodeUpdate{Visibility: "visible", Eligibility: "hold:interaction"}
	if tracker.active != nil && tracker.active.identity.same(identity) {
		tracker.ResetObservation()
		if identity.class == "permission_request" && value.MatchEvidence == "complete" && tracker.active.rule != value.RuleID {
			active := *tracker.active
			active.rule = value.RuleID
			tracker.active = &active
		}
		return update, nil
	}
	candidate := tracker.candidate
	if candidate == nil || !candidate.identity.same(identity) {
		candidate = &observationCandidate{identity: identity, deadline: moment.Monotonic.Add(observationCandidateWindow)}
	}
	if moment.Monotonic.Before(candidate.deadline) {
		tracker.candidate, tracker.idle = candidate, nil
		update.Eligibility, update.NextDeadline = "hold:candidate", new(candidate.deadline)
		return update, nil
	}
	if tracker.last == math.MaxInt64 {
		return EpisodeUpdate{}, errors.New("episode sequence exhausted")
	}
	if tracker.active != nil {
		update.Transitions = append(update.Transitions, tracker.close("superseded", moment.ObservedAt, tracker.active.evidence))
	}
	tracker.last++
	tracker.active = &observationEpisode{identity: identity, sequence: tracker.last, rule: value.RuleID, evidence: evidence}
	tracker.ResetObservation()
	update.Transitions = append(update.Transitions, tracker.episodeDraft("interaction_opened", moment.ObservedAt, evidence))
	return update, nil
}

func (tracker *EpisodeTracker) continues(value detector.Observation) bool {
	return tracker.active != nil && tracker.active.identity.class == "permission_request" && value.Kind == "permission_continuation" &&
		value.MatchEvidence == "complete" && value.ContinuesRuleID != nil && *value.ContinuesRuleID == tracker.active.rule
}

func (tracker *EpisodeTracker) observeBoundary(value detector.Observation, moment ObservationMoment, evidence json.RawMessage) EpisodeUpdate {
	tracker.candidate = nil
	update := EpisodeUpdate{Visibility: "not_visible", Eligibility: "hold:unknown"}
	if tracker.active != nil && value.VerifiedNoninteraction && value.Kind != "unknown" {
		if tracker.idle == nil {
			tracker.idle = new(moment.Monotonic.Add(observationIdleWindow))
		}
		if moment.Monotonic.Before(*tracker.idle) {
			update.NextDeadline = new(*tracker.idle)
		} else {
			update.Transitions = append(update.Transitions, tracker.close("not_visible", moment.ObservedAt, evidence))
			tracker.idle = nil
		}
	} else {
		tracker.idle = nil
	}
	if tracker.active != nil {
		update.Visibility, update.Eligibility = "obscured", "hold:interaction"
	} else if value.Kind == "composer_empty" && value.MatchEvidence == "complete" {
		update.Eligibility = "composer_empty"
	}
	return update
}

func (tracker *EpisodeTracker) episodeDraft(kind broker.RuntimeEventKind, at string, evidence json.RawMessage) TransitionDraft {
	return TransitionDraft{RunID: tracker.run.RunID, EpisodeSeq: new(tracker.active.sequence), Classification: new(tracker.active.identity.class),
		Kind: kind, ObservedAt: at, EvidenceJSON: bytes.Clone(evidence)}
}

func (tracker *EpisodeTracker) close(reason broker.InteractionCloseReason, at string, evidence json.RawMessage) TransitionDraft {
	draft := tracker.episodeDraft("interaction_closed", at, evidence)
	draft.CloseReason = &reason
	tracker.active = nil
	return draft
}

func (tracker *EpisodeTracker) Finish(at string) (EpisodeUpdate, error) {
	if err := checkObservationWallTime(at); err != nil {
		return EpisodeUpdate{}, err
	}
	update := EpisodeUpdate{Visibility: "not_visible", Eligibility: "hold:observer_unavailable"}
	if tracker.active != nil {
		update.Transitions = []TransitionDraft{tracker.close("process_exited", at, tracker.active.evidence)}
	}
	tracker.finished = true
	tracker.ResetObservation()
	return update, nil
}

func Materialize(draft TransitionDraft, sequence int64) (broker.ObservedTransition, error) {
	if draft.RunID <= 0 || sequence <= 0 || (draft.EpisodeSeq == nil) != (draft.Classification == nil) ||
		draft.EpisodeSeq != nil && *draft.EpisodeSeq <= 0 {
		return broker.ObservedTransition{}, errors.New("valid transition identity required")
	}
	if err := checkObservationWallTime(draft.ObservedAt); err != nil {
		return broker.ObservedTransition{}, err
	}
	return broker.ObservedTransition{
		RunID: draft.RunID, EventSeq: sequence, EpisodeSeq: cloneObservationField(draft.EpisodeSeq), Kind: draft.Kind,
		Classification: cloneObservationField(draft.Classification), ObservedAt: draft.ObservedAt, EvidenceJSON: bytes.Clone(draft.EvidenceJSON),
		CloseReason: cloneObservationField(draft.CloseReason), CauseJSON: bytes.Clone(draft.CauseJSON),
	}, nil
}

type ObservedRequest struct {
	EpisodeSeq            int64
	Classification        broker.InteractionClass
	RuleID                string
	OutputSeq, Generation uint64
	operation             *string
	choices               []string
	region                *detector.PermissionRegion
}

type ObservationController struct {
	tracker          *EpisodeTracker
	started          bool
	order            observationOrder
	geometry         *control.PaneGeometry
	minRows, minCols uint16
	update           EpisodeUpdate
	synchronized     bool
	request          *ObservedRequest
	requestInTransit bool
	answers          map[string]detector.AnswerMatch
	generation       uint64
	requestReady     func() bool
}

func NewObservationController(run broker.RunRecord) (*ObservationController, error) {
	if run.RunID <= 0 || run.OwnerEpoch <= 0 || run.OwnerKind != "runner" || run.Status != "starting" ||
		run.ChildPID != nil || run.ChildStartIdentity != nil || run.StartedAt != nil || run.EndedAt != nil || run.RecoveryOriginStatus != nil {
		return nil, errors.New("observation controller requires a fresh starting run")
	}
	agent, ok := backend.Lookup(run.Backend)
	if !ok {
		return nil, errors.New("unknown observer backend")
	}
	tracker, err := NewEpisodeTracker(run)
	if err != nil {
		return nil, err
	}
	rows, cols := agent.ComposerMinimum()
	return &ObservationController{tracker: tracker, minRows: rows, minCols: cols, update: EpisodeUpdate{Visibility: "unknown", Eligibility: "hold:unknown"}}, nil
}

func (controller *ObservationController) Started(run broker.RunRecord) error {
	initial := controller.tracker.run
	if controller.started || run.Owner() != initial.Owner() || run.LaunchNonce != initial.LaunchNonce ||
		run.MemberID != initial.MemberID || run.FleetID != initial.FleetID || run.DirectorMemberID != initial.DirectorMemberID ||
		run.Backend != initial.Backend || !sameObservationValue(run.NativeVersion, initial.NativeVersion) ||
		!run.DatabaseIdentity.Same(initial.DatabaseIdentity) || run.Status != "running" || run.ChildPID == nil || *run.ChildPID <= 0 ||
		run.ChildStartIdentity == nil || strings.TrimSpace(*run.ChildStartIdentity) == "" || run.StartedAt == nil {
		return errors.New("started requires matching committed native child")
	}
	controller.started = true
	return nil
}

func (controller *ObservationController) Observe(frame ObservationFrame, moment ObservationMoment) (EpisodeUpdate, error) {
	if err := controller.order.check(frame.OutputSeq, moment); err != nil {
		return EpisodeUpdate{}, err
	}
	ordered := observationOrder{true, moment.Monotonic, frame.OutputSeq}
	if !controller.started {
		controller.order = ordered
		return controller.update, nil
	}
	screen := frame.View.Screen
	if screen.Rows == 0 || screen.Cols == 0 {
		return EpisodeUpdate{}, fmt.Errorf("%w: invalid detector screen geometry", ObservationDetectorFailure)
	}
	geometry := control.PaneGeometry{Rows: screen.Rows, Columns: screen.Cols, MinRows: controller.minRows, MinColumns: controller.minCols,
		BelowMinimum: screen.Rows < controller.minRows || screen.Cols < controller.minCols}
	if screen.SynchronizedOutput {
		controller.order, controller.geometry, controller.synchronized = ordered, &geometry, true
		controller.tracker.ResetObservation()
		controller.update = EpisodeUpdate{Visibility: "unknown", Eligibility: "hold:unknown"}
		if controller.tracker.active != nil {
			controller.update = EpisodeUpdate{Visibility: "obscured", Eligibility: "hold:interaction"}
		}
		return controller.update, nil
	}
	value, err := detector.Observe(controller.tracker.run.Backend, frame.View)
	if err != nil {
		return EpisodeUpdate{}, fmt.Errorf("%w: %w", ObservationDetectorFailure, err)
	}
	var answers map[string]detector.AnswerMatch
	var region *detector.PermissionRegion
	if value.MatchEvidence == "complete" && (value.Kind == "permission_request" || value.Kind == "question") {
		answers, region, err = detector.MatchAnswersWithRegion(controller.tracker.run.Backend, frame.View, value)
		if err != nil {
			return EpisodeUpdate{}, fmt.Errorf("%w: %w", ObservationDetectorFailure, err)
		}
	}
	tracker := *controller.tracker
	update, err := tracker.Observe(value, frame.OutputSeq, moment)
	if err != nil {
		return EpisodeUpdate{}, err
	}
	if update.Eligibility == "hold:unknown" && value.Kind == "unknown" && geometry.BelowMinimum {
		update.Eligibility = "hold:geometry"
	}
	if err := controller.recordRequest(tracker.active, update, value, frame, answers, region); err != nil {
		return EpisodeUpdate{}, err
	}
	*controller.tracker = tracker
	controller.order, controller.geometry, controller.synchronized = ordered, &geometry, false
	controller.update = EpisodeUpdate{Visibility: update.Visibility, Eligibility: update.Eligibility, NextDeadline: cloneObservationField(update.NextDeadline)}
	return update, nil
}

func (controller *ObservationController) Poll(frame ObservationFrame, moment ObservationMoment) (EpisodeUpdate, error) {
	if err := controller.order.check(frame.OutputSeq, moment); err != nil {
		return EpisodeUpdate{}, err
	}
	if controller.started && controller.geometry == nil || frame.OutputSeq != controller.order.seq || frame.View.Screen.SynchronizedOutput != controller.synchronized ||
		controller.update.NextDeadline != nil && !moment.Monotonic.Before(*controller.update.NextDeadline) {
		return controller.Observe(frame, moment)
	}
	controller.order = observationOrder{true, moment.Monotonic, frame.OutputSeq}
	update := controller.update
	update.NextDeadline = cloneObservationField(update.NextDeadline)
	return update, nil
}

func (controller *ObservationController) recordRequest(active *observationEpisode, update EpisodeUpdate, observation detector.Observation,
	frame ObservationFrame, answers map[string]detector.AnswerMatch, region *detector.PermissionRegion,
) error {
	old := controller.request
	var next *ObservedRequest
	if active != nil && update.Eligibility == "hold:interaction" && len(answers) != 0 {
		next = &ObservedRequest{
			EpisodeSeq: active.sequence, Classification: active.identity.class, RuleID: observation.RuleID, OutputSeq: frame.OutputSeq,
			operation: cloneObservationField(observation.Operation), choices: slices.Clone(observation.Choices), region: region,
		}
	} else if old != nil && active != nil && old.EpisodeSeq == active.sequence && len(update.Transitions) == 0 &&
		!observation.VerifiedNoninteraction && !isPermissionBoundary(observation.Kind) && old.region.MatchesTransit(frame.View) {
		controller.requestInTransit = true
		return nil
	}
	same := old == nil && next == nil || old != nil && next != nil && old.EpisodeSeq == next.EpisodeSeq &&
		old.Classification == next.Classification && old.RuleID == next.RuleID &&
		sameObservationValue(old.operation, next.operation) && slices.Equal(old.choices, next.choices) &&
		old.region.SameGeometry(next.region) && sameObservationAnswers(controller.answers, answers)
	if !same {
		if controller.generation == math.MaxUint64 {
			return errors.New("permission request generation exhausted")
		}
		controller.generation++
	}
	if next != nil {
		next.Generation = controller.generation
	}
	controller.request, controller.answers = next, answers
	controller.requestInTransit = false
	return nil
}

func isPermissionBoundary(kind string) bool {
	switch kind {
	case "permission_request", "permission_continuation", "question", "unknown_interaction":
		return true
	default:
		return false
	}
}

func sameObservationAnswers(old, next map[string]detector.AnswerMatch) bool {
	if len(old) != len(next) {
		return false
	}
	for id, answer := range old {
		current, ok := next[id]
		if !ok || !sameObservationValue(answer.FocusedChoiceID, current.FocusedChoiceID) || !maps.Equal(answer.ChoiceLabels, current.ChoiceLabels) {
			return false
		}
	}
	return true
}

func sameObservationValue[T comparable](a, b *T) bool {
	return a == nil && b == nil || a != nil && b != nil && *a == *b
}

func (controller *ObservationController) CurrentRequest() *ObservedRequest {
	if controller.synchronized || controller.requestInTransit || controller.requestReady != nil && !controller.requestReady() {
		return nil
	}
	return cloneObservationField(controller.request)
}

func (controller *ObservationController) PermissionRequestInTransit() bool {
	return !controller.synchronized && controller.requestInTransit && controller.request != nil &&
		(controller.requestReady == nil || controller.requestReady())
}

func (controller *ObservationController) ActiveEpisode() (int64, broker.InteractionClass, bool) {
	return controller.tracker.ActiveEpisode()
}

func (controller *ObservationController) RequestGeneration() uint64 { return controller.generation }

func (controller *ObservationController) Health(writer ObservationWriterStatus) control.ObservationHealth {
	degraded := writer.Diagnostic != nil || writer.GapOpenSince != nil || writer.Fenced
	eligibility := controller.update.Eligibility
	if degraded || writer.PendingCount != 0 {
		eligibility = "hold:gap"
	}
	health := control.ObservationHealth{Visibility: controller.update.Visibility, Eligibility: eligibility,
		Degraded: degraded, PendingCount: writer.PendingCount, GapCount: writer.GapCount,
		GapOpenSince: cloneObservationField(writer.GapOpenSince), Geometry: cloneObservationField(controller.geometry)}
	if degraded {
		health.Diagnostic = new(string(ObservationSinkFailure))
	}
	if writer.Diagnostic != nil {
		health.WriterDiagnostic = new(broker.DiagnosticText(*writer.Diagnostic))
	}
	return health
}
