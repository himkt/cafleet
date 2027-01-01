package runner

import (
	"crypto/rand"
	"encoding/json"
	"errors"
	"io"
	"math"
	"reflect"
	"slices"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/authority"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
)

type coordinatorPermission struct {
	request                    control.InputRequest
	episode                    authority.Episode
	deadline                   time.Time
	bound                      *authority.Request
	plan                       backend.AnswerPlan
	focus                      string
	next                       int
	ordered                    bool
	generation, gap, lastWrite uint64
}

type permissionScreen struct {
	observed detector.Observation
	request  *authority.Request
	plans    []backend.AnswerPlan
	choices  map[string]control.InputSupportedChoice
}

func (c *InputCoordinator) receivePermission(request control.InputRequest, observation CoordinatorObservation, deadline time.Time) (*control.InputReply, error) {
	run := c.options.Run
	owner := authority.Owner{
		RunID: run.RunID, Epoch: run.OwnerEpoch, PID: run.OwnerPID, Kind: string(run.OwnerKind),
		StartIdentity: run.OwnerStartIdentity, Nonce: run.LaunchNonce, Backend: run.Backend,
		DatabaseIdentityJSON: run.DatabaseIdentityJSON,
	}
	if c.permissionAuthority == nil {
		c.permissionAuthority = authority.NewController(c.conn, owner, c.options.Now, rand.Reader)
	}
	episode, classification, err := c.permissionOpening(request, deadline)
	if err != nil {
		return nil, err
	}
	proof := c.options.Transport.CurrentInputProof(deadline)
	if !c.permissionViewCurrent(observation.View) {
		return nil, errors.New("permission screen observation changed")
	}
	screen, err := c.permissionScreen(observation.View)
	if err != nil {
		return nil, err
	}
	live, drain := c.permissionEvidence(episode, screen.request, proof, deadline)
	if observation.Ordered != nil {
		live.Generation = observation.Ordered.RequestGeneration()
		checkPermissionObservation(observation.Ordered, screen, &live)
	}
	if request.Kind == "permission_inspect" {
		inspection, err := c.permissionAuthority.Inspect(live, drain, deadline)
		if err != nil {
			return nil, err
		}
		return c.permissionInspection(live, screen, classification, inspection)
	}
	if c.active != nil || c.permission != nil || c.reconciliation != nil || c.deliveryResult != nil {
		return c.permissionReply(request, authority.Reply{Status: authority.Held, Reason: "another programmatic input is pending"}, live.OutputSeq), nil
	}
	key := authority.AnswerKey{Decision: permissionValue(request.Decision), Choice: permissionValue(request.Choice)}
	reply, err := c.permissionAuthority.Respond(authority.Response{
		Owner: owner, DirectorID: request.Identity.DirectorMemberID, EventID: request.EventID,
		InteractionID: request.InteractionID, Token: request.RequestToken,
		Key: key,
	}, live, deadline)
	if err != nil {
		return nil, err
	}
	if reply.Status != authority.Pending {
		return c.permissionReply(request, reply, live.OutputSeq), nil
	}
	i := slices.IndexFunc(screen.request.Plans, func(plan authority.Plan) bool { return plan.Key == key })
	c.permission = &coordinatorPermission{
		request: request, episode: episode, deadline: deadline, bound: screen.request, plan: screen.plans[i],
		focus: screen.request.Focus, generation: live.Generation, gap: live.Gap, ordered: observation.Ordered != nil,
	}
	return nil, nil
}

func permissionValue(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

func (c *InputCoordinator) permissionOpening(request control.InputRequest, deadline time.Time) (authority.Episode, string, error) {
	var view broker.RuntimeEventView
	if err := c.withBudget(deadline, func() error {
		var err error
		view, err = broker.GetEvent(c.conn, request.EventID)
		return err
	}); err != nil {
		return authority.Episode{}, "", err
	}
	event, interaction, run := view.Event, view.Interaction, view.Run.Run
	if run.RunID != c.options.Run.RunID || event.Kind != "interaction_opened" || event.ArchiveReason != nil ||
		event.MessageID == nil || interaction == nil || interaction.InteractionID != request.InteractionID ||
		view.Run.CurrentInteractionID == nil || *view.Run.CurrentInteractionID != interaction.InteractionID {
		return authority.Episode{}, "", errors.New("permission response does not identify a current opening event")
	}
	var evidence struct {
		RuleID string `json:"rule_id"`
	}
	if err := json.Unmarshal(interaction.EvidenceJSON, &evidence); err != nil {
		return authority.Episode{}, "", err
	}
	return authority.Episode{
		MemberID: run.MemberID, FleetID: run.FleetID, DirectorID: run.DirectorMemberID,
		EventID: event.EventID, MessageID: *event.MessageID, InteractionID: interaction.InteractionID,
		EpisodeSeq: interaction.EpisodeSeq, OpeningRule: evidence.RuleID,
	}, string(interaction.Classification), nil
}

func (c *InputCoordinator) permissionScreen(view detector.View) (permissionScreen, error) {
	run := c.options.Run
	observed, err := detector.Observe(run.Backend, view)
	if err != nil {
		return permissionScreen{}, err
	}
	result := permissionScreen{observed: observed}
	if observed.MatchEvidence != "complete" || (observed.Kind != "permission_request" && observed.Kind != "question") {
		return result, nil
	}
	matches, err := detector.MatchAnswers(run.Backend, view, observed)
	if err != nil {
		return permissionScreen{}, err
	}
	request := &authority.Request{
		Kind: observed.Kind, Rule: observed.RuleID, Semantic: permissionValue(observed.Operation),
		Choices: observed.Choices,
	}
	for _, plan := range c.agent.AnswerPlans(observed.RuleID) {
		matched, ok := matches[plan.Capability.AnswerRuleID]
		if !ok {
			continue
		}
		request.Focus = permissionValue(matched.FocusedChoiceID)
		if gate := plan.Stages[0].Gate; gate != nil && (gate.Kind != "focus" || gate.ID != request.Focus) {
			continue
		}
		converted := authority.Plan{
			ID: plan.Capability.AnswerRuleID, Backend: run.Backend, Rule: observed.RuleID, Choice: plan.ChoiceID,
			Persistent: plan.ChoiceScope == "persistent",
			Key: authority.AnswerKey{
				Decision: permissionValue(plan.Capability.Key.Decision), Choice: permissionValue(plan.Capability.Key.Choice),
			},
		}
		for _, stage := range plan.Stages {
			step := authority.Stage{Bytes: stage.Bytes}
			if stage.Gate != nil {
				step.Focus = stage.Gate.ID
			}
			converted.Stages = append(converted.Stages, step)
		}
		result.plans = append(result.plans, plan)
		request.Plans = append(request.Plans, converted)
		if key := converted.Key.Choice; key != "" {
			label, ok := matched.ChoiceLabels[key]
			if !ok || label == "" {
				return permissionScreen{}, errors.New("tested permission choice has no observed label")
			}
			if result.choices == nil {
				result.choices = make(map[string]control.InputSupportedChoice)
			}
			result.choices[key] = control.InputSupportedChoice{
				ChoiceID: key, Label: label, Scope: string(plan.ChoiceScope),
			}
		}
	}
	result.request = request
	return result, nil
}

func (c *InputCoordinator) permissionEvidence(episode authority.Episode, request *authority.Request, proof *DrainedInput, deadline time.Time) (authority.Observation, authority.Drain) {
	t := c.options.Transport
	live := authority.Observation{
		Episode: episode, Request: request, Instance: t.ResizeGeneration(), Turn: t.turn,
		Human: t.HumanGeneration(), Pointer: t.PointerGeneration(), OutputSeq: t.sequence,
	}
	switch {
	case c.closing || c.deferredFailure:
		live.Blocker = "permission input is fenced"
	case c.reconciliation != nil:
		live.Blocker = "reconciliation is awaiting its first delivery result"
	case t.ManualInputPending():
		live.Blocker = "outer input pending"
	}
	if proof == nil || c.writer.ValidatePermission(proof, deadline) != nil || !t.PreviewScreenCurrent() {
		return live, authority.Drain{}
	}
	live.Gap = proof.ObservationGapCount()
	return live, authority.Drain{
		Instance: live.Instance, Turn: proof.turn, OutputSeq: proof.OutputSequence,
		Human: proof.HumanGeneration, Pointer: proof.PointerGeneration,
		Complete: true, Quiescent: true, Healthy: true,
	}
}

func (c *InputCoordinator) permissionInspection(live authority.Observation, screen permissionScreen, classification string, inspected authority.Inspection) (*control.InputReply, error) {
	episode, run := live.Episode, c.options.Run
	rule := screen.observed.RuleID
	if rule == "" {
		rule = episode.OpeningRule
	}
	evidence, err := broker.RunEvidence(run, rule, live.OutputSeq)
	if err != nil {
		return nil, err
	}
	inspection := &control.InputInspection{
		EventID: episode.EventID, MessageID: episode.MessageID, MemberID: episode.MemberID,
		FleetID: episode.FleetID, DirectorMemberID: episode.DirectorID, RunID: run.RunID,
		OwnerEpoch: run.OwnerEpoch, InteractionID: episode.InteractionID, EpisodeSeq: episode.EpisodeSeq,
		Classification: &classification, Visibility: "obscured", Backend: run.Backend, NativeVersion: run.NativeVersion,
		AnswerCapability: "unknown", SupportedDecisions: []string{}, SupportedChoices: []control.InputSupportedChoice{},
		OutputSeq: live.OutputSeq, Evidence: evidence,
	}
	if screen.request != nil && screen.request.Kind == classification {
		inspection.Visibility = "visible"
	}
	if inspected.Token == "" {
		inspection.CapabilityReason = new(inspected.Reason)
		return &control.InputReply{Inspection: inspection}, nil
	}
	inspection.AnswerCapability, inspection.RequestToken = "tested", &inspected.Token
	if len(screen.plans) == 1 {
		inspection.AnswerRuleID = new(screen.plans[0].Capability.AnswerRuleID)
	}
	for _, key := range inspected.Keys {
		if key.Decision != "" {
			inspection.SupportedDecisions = append(inspection.SupportedDecisions, key.Decision)
			continue
		}
		choice, ok := screen.choices[key.Choice]
		if !ok {
			return nil, errors.New("tested permission choice has no observed label")
		}
		inspection.SupportedChoices = append(inspection.SupportedChoices, choice)
	}
	return &control.InputReply{Inspection: inspection}, nil
}

func (c *InputCoordinator) advancePermission(turn CoordinatorTurn, turnDeadline time.Time) (*control.InputReply, error) {
	pending := c.permission
	deadline := earlierCoordinatorDeadline(pending.deadline, turnDeadline)
	var screen permissionScreen
	current := c.permissionViewCurrent(turn.Observation.View)
	if current {
		var err error
		screen, err = c.permissionScreen(turn.Observation.View)
		current = err == nil
	}
	live, drain := c.permissionEvidence(pending.episode, screen.request, turn.Proof, deadline)
	ordered := turn.Observation.Ordered
	if drain.Complete && current && pending.matchesCursorTransit(ordered, live.OutputSeq) {
		live.Request = pending.waitingRequest()
		drain = authority.Drain{}
	} else if drain.Complete {
		var generation *uint64
		if ordered != nil {
			generation = new(ordered.RequestGeneration())
			checkPermissionObservation(ordered, screen, &live)
		}
		live.Request = pending.stageRequest(screen, turn.Proof, generation)
	} else {
		live.Gap = pending.gap
		live.Request = pending.waitingRequest()
	}
	if !current || pending.ordered != (ordered != nil) {
		live.Blocker = "permission screen observation changed"
	}
	live.Generation = pending.generation
	reply, err := c.permissionAuthority.Advance(live, drain, func(data []byte) authority.WriteResult {
		written := c.writePermissionStage(turn, data, deadline)
		if written.Kind == authority.WriteCount && written.Count == len(data) {
			pending.next++
			pending.lastWrite = live.OutputSeq
		}
		return written
	})
	if err != nil || reply.Status != authority.Pending {
		c.permission = nil
	}
	if err != nil || reply.Status == authority.Pending {
		return nil, err
	}
	return c.permissionReply(pending.request, reply, live.OutputSeq), nil
}

func (p *coordinatorPermission) matchesCursorTransit(ordered *ObservationController, sequence uint64) bool {
	return p.ordered && ordered != nil && ordered.PermissionRequestInTransit() && ordered.order.seq == sequence &&
		ordered.request.EpisodeSeq == p.episode.EpisodeSeq && ordered.request.RuleID == p.bound.Rule &&
		ordered.RequestGeneration() == p.generation
}

func (c *InputCoordinator) permissionViewCurrent(view detector.View) bool {
	return reflect.DeepEqual(c.options.Transport.Snapshot().Screen, view.Screen)
}

func (p *coordinatorPermission) waitingRequest() *authority.Request {
	request := *p.bound
	request.Focus = p.focus
	return &request
}

func checkPermissionObservation(ordered *ObservationController, screen permissionScreen, live *authority.Observation) {
	if live.Blocker != "" {
		return
	}
	episode, class, active := ordered.ActiveEpisode()
	kind := screen.observed.Kind
	if kind == "permission_continuation" && class == "permission_request" {
		kind = string(class)
	}
	if !active || episode != live.Episode.EpisodeSeq || string(class) != kind || ordered.order.seq != live.OutputSeq ||
		ordered.update.Visibility != "visible" || ordered.update.Eligibility != "hold:interaction" {
		live.Blocker = "permission request is not the current visible interaction"
		return
	}
	if screen.request != nil && len(screen.request.Plans) != 0 {
		request := ordered.CurrentRequest()
		if request == nil || request.EpisodeSeq != episode || request.RuleID != screen.request.Rule || request.OutputSeq != live.OutputSeq {
			live.Blocker = "current executable permission request unavailable"
		}
	}
}

func (p *coordinatorPermission) stageRequest(screen permissionScreen, proof *DrainedInput, generation *uint64) *authority.Request {
	if p.next == 0 {
		if generation != nil && *generation != p.generation {
			return nil
		}
		return screen.request
	}
	gate := p.plan.Stages[p.next].Gate
	if gate == nil {
		return screen.request
	}
	observed := screen.observed
	var focus string
	switch {
	// Authority advances within the original request. Project a verified terminal
	// continuation onto that request only for its selected screen gate.
	case gate.Kind == "screen" && observed.Kind == "permission_continuation" &&
		observed.MatchEvidence == "complete" && observed.RuleID == gate.ID &&
		permissionValue(observed.ContinuesRuleID) == p.bound.Rule:
		focus = gate.ID
	case screen.request != nil && screen.request.Kind == p.bound.Kind && screen.request.Rule == p.bound.Rule &&
		screen.request.Semantic == p.bound.Semantic && slices.Equal(screen.request.Choices, p.bound.Choices):
		focus = screen.request.Focus
	default:
		return nil
	}
	if focus == p.focus {
		if generation != nil && *generation != p.generation {
			return nil
		}
		return p.waitingRequest()
	}
	if focus != gate.ID || !proof.ObservesChildOutputAfter(p.lastWrite) || p.generation == math.MaxUint64 ||
		generation != nil && *generation != p.generation+1 {
		return nil
	}
	p.generation++
	p.focus = focus
	return p.waitingRequest()
}

func (c *InputCoordinator) permissionReply(request control.InputRequest, reply authority.Reply, sequence uint64) *control.InputReply {
	response := &control.InputPermissionResponse{
		MemberID: c.options.Run.MemberID, RunID: c.options.Run.RunID, OwnerEpoch: c.options.Run.OwnerEpoch,
		EventID: request.EventID, InteractionID: request.InteractionID, Decision: request.Decision, Choice: request.Choice,
		OutputSeq: &sequence,
	}
	response.Status = [...]string{authority.Held: "held", authority.Rejected: "rejected", authority.Accepted: "accepted", authority.Uncertain: "uncertain"}[reply.Status]
	response.Stage = [...]string{authority.ZeroBytes: "zero_bytes", authority.Partial: "partial", authority.Submitted: "submitted", authority.Unknown: "unknown"}[reply.Progress]
	if reply.Reason != "" {
		response.Reason = new(reply.Reason)
	}
	return &control.InputReply{PermissionResponse: response}
}

func (c *InputCoordinator) writePermissionStage(turn CoordinatorTurn, data []byte, deadline time.Time) authority.WriteResult {
	if turn.Outer == nil || turn.Native == nil {
		return authority.WriteResult{Kind: authority.WriteFailedZero, Err: errors.New("permission transport endpoints are absent")}
	}
	t := c.options.Transport
	guard := &permissionWriteGuard{proof: turn.Proof}
	guard.prepare = func() error {
		if err := c.checkOwner(); err != nil {
			return err
		}
		blocked, err := broker.HasUnresolvedOrdinaryAttempt(c.conn, c.options.Run.RunID)
		if err != nil {
			return err
		}
		if blocked {
			return errors.New("an ordinary input attempt is unresolved")
		}
		status, err := t.PollPreviewOuter(turn.Outer, deadline)
		if err != nil {
			return err
		}
		if status != "quiet" {
			return errors.New("outer input changed before permission write")
		}
		status, err = t.PollPreviewChild(turn.Native, deadline)
		if err != nil {
			return err
		}
		if status != "quiet" {
			return syscall.EAGAIN
		}
		if err := c.writer.ValidatePermission(turn.Proof, deadline); err != nil {
			return err
		}
		if c.validateBoundary != nil {
			return c.validateBoundary()
		}
		return nil
	}
	_, err := c.writer.WriteProgrammatic(turn.Native, data, guard, deadline)
	if guard.recorded {
		return guard.result
	}
	if guard.possible {
		return authority.WriteResult{Kind: authority.WriteUnknown, Err: err}
	}
	if errors.Is(err, syscall.EAGAIN) || errors.Is(err, ErrPreviewNotAttempted) {
		return authority.WriteResult{Kind: authority.WriteRetryZero}
	}
	return authority.WriteResult{Kind: authority.WriteFailedZero, Err: err}
}

type permissionWriteGuard struct {
	proof              *DrainedInput
	prepare            func() error
	possible, recorded bool
	result             authority.WriteResult
}

func (g *permissionWriteGuard) BeginWrite(transport *Transport, offered []byte, deadline time.Time) (time.Time, error) {
	if len(offered) == 0 {
		return time.Time{}, errors.New("permission stage has no bytes")
	}
	if err := g.prepare(); err != nil {
		return time.Time{}, err
	}
	return deadline, transport.ConsumeInputProof(g.proof, deadline)
}

func (g *permissionWriteGuard) MarkIOPossible()             { g.possible = true }
func (g *permissionWriteGuard) WritesComposerLiteral() bool { return false }
func (g *permissionWriteGuard) Deferred() bool              { return false }

func (g *permissionWriteGuard) RecordWriteResult(count int, err error, offered int) error {
	g.recorded = true
	switch {
	case count < 0 || count > offered:
		g.result = authority.WriteResult{Kind: authority.WriteUnknown, Err: err}
	case count > 0:
		g.result = authority.WriteResult{Kind: authority.WriteCount, Count: count, Err: err}
	case errors.Is(err, ErrPreviewNotAttempted), errors.Is(err, syscall.EAGAIN),
		errors.Is(err, syscall.EWOULDBLOCK), errors.Is(err, syscall.EINTR):
		g.result = authority.WriteResult{Kind: authority.WriteRetryZero}
	case err != nil:
		g.result = authority.WriteResult{Kind: authority.WriteFailedZero, Err: err}
	default:
		g.result = authority.WriteResult{Kind: authority.WriteFailedZero, Err: io.ErrNoProgress}
	}
	return nil
}
