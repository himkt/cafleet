//go:build darwin || linux

package runner

import (
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/ncruces/go-sqlite3"
)

const (
	memberInboxPeriod = 250 * time.Millisecond
	memberDraftPeriod = 50 * time.Millisecond
)

var (
	_ InputTurnIO           = (*memberService)(nil)
	_ runningRequestHandler = (*memberService)(nil)
)

type serviceInput struct {
	service                     *memberService
	coordinator                 *InputCoordinator
	preview                     *Preview
	writer                      *NativeWriter
	pasteFraming                backend.LiteralFraming
	inboxAt, draftAt            time.Time
	inboxDue, draftDue          bool
	resizePending, shuttingDown bool
	verifiedSubmit              uint64
}

func newServiceInput(s *memberService) (*serviceInput, error) {
	coordinator, err := NewInputCoordinator(s.conn, CoordinatorOptions{
		Run: s.run, Placement: s.placement, DatabaseURL: s.databaseURL, Transport: s.transport, Now: s.Now,
		EnqueueDeliveryResult: s.events.EnqueueDeliveryResult, EnqueueDeliveryStalled: s.events.EnqueueDeliveryStalled,
	})
	if err != nil {
		return nil, err
	}
	coordinator.validateBoundary = func() error {
		if err := s.handshake.runLock.Validate(s.conn, s.run.Owner()); err != nil {
			return err
		}
		return s.checkInputBoundary()
	}
	plan := coordinator.agent.ComposerPlan("prompt")
	if err := s.transport.SetManualSubmitKey(plan.Submit()); err != nil {
		return nil, err
	}
	input := &serviceInput{
		service: s, coordinator: coordinator, writer: NewNativeWriter(s.transport),
		pasteFraming: plan.LiteralFraming(),
	}
	options := PreviewOptions{
		RecipientID: s.run.MemberID, Source: "member", Backend: coordinator.agent,
		Framing: "plain", DatabaseURL: s.databaseURL, Placement: s.placement, Now: s.Now,
		PreparePasteCleanup: input.preparePasteCleanup,
		LookupDiagnostic: func(err error) {
			s.RecordInputDiagnostic("preview_sweep", "lookup offer: "+err.Error())
		},
		Validate: func(conn *sqlite3.Conn) (bool, error) {
			if conn != s.conn {
				return false, errors.New("member preview database connection changed")
			}
			if err := s.handshake.runLock.Validate(conn, s.run.Owner()); err != nil {
				return false, err
			}
			if err := coordinator.checkOwner(); err != nil {
				return false, err
			}
			blocked, err := broker.HasUnresolvedOrdinaryAttempt(conn, s.run.RunID)
			return !blocked, err
		},
	}
	if s.lookup != nil {
		options.Submitted = s.lookup.Submitted
	}
	input.preview, err = NewPreview(s.conn, options)
	if err != nil {
		return nil, err
	}
	return input, nil
}

func (*memberService) Now() time.Time { return time.Now() }

func (*memberService) Sample() (clock.Sample, error) { return clock.Now() }

func (s *memberService) Health() (control.HealthSnapshot, error) {
	health := s.events.InputHealth()
	snapshot := control.HealthSnapshot{
		Identity: artifact.ControlIdentityFromRun(s.run), Runner: s.runner, Child: &s.child,
		OutputSeq: s.transport.Snapshot().OutputSequence, Observation: &health,
	}
	preview := s.input.preview
	switch {
	case preview.fencedID != 0:
		snapshot.MessageDelivery = &control.MessageDelivery{State: "fenced", MessageID: preview.fencedID}
	case preview.slot != nil && preview.slot.pending:
		snapshot.MessageDelivery = &control.MessageDelivery{State: "accounting_pending", MessageID: preview.slot.attempt.MessageID}
	}
	return snapshot, nil
}

func (s *memberService) ReceiveInput(peerID uint64, request control.InputRequest, deadline time.Time) (*control.InputReply, error) {
	if s.TerminateRequested() {
		return nil, errors.New("member runner is shutting down")
	}
	if request.Kind == "permission_inspect" || request.Kind == "permission_respond" {
		if s.ResizeRequested() {
			return nil, errors.New("terminal resize pending during permission request")
		}
		drain, err := s.Quiesce(deadline)
		if err != nil {
			return nil, err
		}
		if drain.Proof == nil {
			return nil, fmt.Errorf("permission request requires a current input drain: %s", drain.Blocker)
		}
		if err := s.checkInputBoundary(); err != nil {
			return nil, err
		}
		if proof := s.transport.CurrentInputProof(deadline); proof == nil || proof.OutputSequence != s.events.latest.OutputSeq {
			return nil, errors.New("permission request input drain is stale")
		}
	}
	reply, err := s.input.coordinator.Receive(request, s.coordinatorObservation(), deadline)
	if err != nil || reply != nil {
		return reply, err
	}
	if err := s.turns.AdmitClient(peerID, deadline); err != nil {
		return nil, err
	}
	s.InvalidatePreviewChat()
	return nil, nil
}

func (s *memberService) RequestShutdown(_ uint64, admitted time.Time) error {
	deadlines := s.selectShutdown(admitted)
	s.input.gateShutdown(deadlines.StorageDeadline())
	return nil
}

func (s *memberService) TerminateRequested() bool {
	return s.shutdown != nil || s.ctx.Err() != nil
}

func (s *memberService) ShutdownDeadlines() lifecycle.ShutdownDeadlines {
	deadlines := s.selectShutdown(s.Now())
	s.input.gateShutdown(deadlines.StorageDeadline())
	return deadlines
}

func (s *memberService) ObserveExit() (*lifecycle.ShutdownDeadlines, error) {
	if s.nativeExit == nil {
		exit, err := s.process.TryWait()
		if err != nil || exit == nil {
			return nil, err
		}
		s.nativeExit = exit
	}
	deadlines := s.selectShutdown(s.Now())
	return &deadlines, nil
}

func (input *serviceInput) gateShutdown(deadline time.Time) {
	if input.shuttingDown {
		return
	}
	input.shuttingDown = true
	input.service.transport.InvalidateInputDrain()
	input.service.InvalidatePreviewChat()
	input.service.lookup.Cancel()
	input.coordinator.GateShutdown(deadline)
}

func (s *memberService) ResizeRequested() bool {
	input := s.input
	select {
	case _, ok := <-s.resize:
		if !ok {
			return input.resizePending
		}
		input.resizePending = true
		s.transport.InvalidateInputDrain()
		s.InvalidatePreviewChat()
	default:
	}
	return input.resizePending
}

func (input *serviceInput) takeResize() bool {
	pending := input.service.ResizeRequested()
	input.resizePending = false
	return pending
}

func (s *memberService) checkInputBoundary() error {
	if s.TerminateRequested() || s.ResizeRequested() {
		return ErrPreviewNotAttempted
	}
	shutdown, err := s.ObserveExit()
	if err != nil {
		return err
	}
	if shutdown != nil {
		return ErrPreviewNotAttempted
	}
	return nil
}

func (s *memberService) PollControl() error { return s.control.Poll(s.ctx, s) }

func (s *memberService) TickTransport() (TransportProgress, error) {
	if err := s.run.DatabaseIdentity.CheckFile(s.conn); err != nil {
		return TransportProgress{}, err
	}
	return s.transport.Tick(s.reader, shutdownPTY{s.process.Terminal()}, s.display, s.events)
}

func (s *memberService) PollObservation() error {
	return s.events.Poll(s.transport.Snapshot())
}

func (s *memberService) State() InputTurnState {
	input := s.input
	state := input.coordinator.TurnState()
	health := s.events.InputHealth()
	state.Visibility, state.Eligibility = health.Visibility, health.Eligibility
	state.PreviewOccupied = input.preview.slot != nil
	state.AccountingPending = input.preview.fencedID == 0 && state.PreviewOccupied && input.preview.slot.pending
	state.InboxDue, state.DraftDue = input.inboxDue, input.draftDue
	state.CanStagePreview = state.CanStagePreview && input.preview.fencedID == 0 && s.previewObservationHealthy()
	return state
}

func (s *memberService) previewObservationHealthy() bool {
	return observationBlocker(s.events.InputHealth()) == ""
}

func (s *memberService) TrackMessageEligibility(terminating bool) {
	input := s.input
	now := s.Now()
	input.inboxDue = !now.Before(input.inboxAt)
	if input.inboxDue {
		input.inboxAt = now.Add(memberInboxPeriod)
	}
	input.draftDue = input.preview.slot != nil && !now.Before(input.draftAt)
	if input.draftDue {
		input.draftAt = now.Add(memberDraftPeriod)
	}
	if terminating || !s.previewObservationHealthy() || input.preview.fencedID != 0 ||
		input.preview.slot != nil && !input.coordinator.CanEnterPreview() {
		s.InvalidatePreviewChat()
	}
}

func (s *memberService) InvalidatePreviewChat() { s.transport.InvalidatePreviewChat() }

func (s *memberService) Quiesce(deadline time.Time) (InputDrain, error) {
	return s.transport.QuiesceForInput(s.reader, shutdownPTY{s.process.Terminal()}, s.display, s.events, deadline)
}

func (s *memberService) coordinatorObservation() CoordinatorObservation {
	return CoordinatorObservation{
		View: s.events.View(), Ordered: s.events.Controller(),
		PreviewOccupied: s.input.preview.slot != nil,
	}
}

func (s *memberService) AdvanceInput(proof *DrainedInput, deadline time.Time) (*control.InputReply, error) {
	return s.input.coordinator.Advance(CoordinatorTurn{
		Observation: s.coordinatorObservation(), Proof: proof, Outer: s.reader, Native: shutdownPTY{s.process.Terminal()},
	}, deadline)
}

func (s *memberService) HousekeepQueue() error {
	deadline := s.Now().Add(memberInboxPeriod)
	housekeepErr := s.input.coordinator.HousekeepQueue(deadline)
	waitErr := s.input.coordinator.TrackDeliveryWait(s.events.InputHealth(), deadline)
	return errors.Join(housekeepErr, waitErr)
}

func (s *memberService) DeferredPreflight() (bool, error) {
	return s.input.coordinator.DeferredPreflight(s.Now().Add(memberInboxPeriod))
}

func (s *memberService) DeferredTransportFailed() { s.input.coordinator.DeferredTransportFailed() }

func (s *memberService) PendingAttemptFailed(deadline time.Time, cause error) (*control.InputReply, error) {
	return s.input.coordinator.PendingAttemptFailed(deadline, cause)
}

func (s *memberService) ContinueReconciliation(deadline time.Time) (*control.InputReply, error) {
	return s.input.coordinator.ContinueReconciliation(deadline)
}

func (s *memberService) FinishPendingAttempt() { s.input.coordinator.FinishPendingAttempt() }

func (s *memberService) DeferredFailed() bool { return s.input.coordinator.DeferredFailed() }

func (s *memberService) RecordInputDiagnostic(source, detail string) {
	s.events.RecordInputDiagnostic(source, detail)
}

func (s *memberService) RetryPreviewAccounting() {
	preview := s.input.preview
	if preview.fencedID != 0 || preview.slot == nil || !preview.slot.pending {
		return
	}
	report, err := preview.retryPreviewAccounting(preview.slot, s.Now().Add(previewSettlementBudget))
	s.recordPreviewDiagnostic(report, err)
}

func (s *memberService) recordPreviewDiagnostic(report PreviewReport, err error) {
	if err == nil || err == ErrPreviewNotAttempted {
		return
	}
	detail := err.Error()
	if report.MessageID != nil {
		detail = fmt.Sprintf("message %d: %s", *report.MessageID, detail)
	}
	s.RecordInputDiagnostic("preview_sweep", detail)
}

func (s *memberService) AdvancePreview(proof *DrainedInput, deadline time.Time) error {
	input := s.input
	preview := input.preview
	if err := input.writer.ValidatePermission(proof, deadline); err != nil {
		s.InvalidatePreviewChat()
		return nil
	}
	if !s.previewObservationHealthy() || !s.transport.PreviewScreenCurrent() || proof.OutputSequence != s.events.latest.OutputSeq {
		s.InvalidatePreviewChat()
		return nil
	}
	view := s.events.View()
	if err := s.trackPreviewChat(view, proof); err != nil {
		return err
	}
	stage := preview.slot == nil
	if stage {
		preview.options.Framing = "plain"
		if view.Screen.BracketedPaste {
			preview.options.Framing = input.pasteFraming
		}
	} else if preview.slot.pending || preview.fencedID != 0 {
		return nil
	}
	empty, err := preview.emptyPreview(view, "admission")
	if err != nil {
		return err
	}
	blocksStage := s.transport.ComposerLiteralBlocksPreview(proof, empty, deadline)
	observation := PreviewObservation{
		View: view, ScreenSeq: proof.OutputSequence, EditorGeneration: s.transport.EditorInputGeneration(),
		ObservationGaps: proof.ObservationGapCount(), Quiescent: true, ManualInputPending: s.transport.ManualInputPending(),
		AllowStage: stage && !blocksStage && input.coordinator.CanStagePreview(), AllowEnter: input.coordinator.CanEnterPreview(),
	}
	report, err := preview.Step(observation, deadline, input.previewWriter(proof, stage))
	if report.MessageID == nil && err != nil && !errors.Is(err, ErrPreviewNotAttempted) {
		return err
	}
	s.recordPreviewDiagnostic(report, err)
	return nil
}

func (input *serviceInput) preparePasteCleanup(deadline time.Time) (PreviewWriter, error) {
	s := input.service
	if err := s.checkInputBoundary(); err != nil {
		return nil, err
	}
	slot := input.preview.slot
	if slot == nil {
		return nil, errors.New("paste cleanup requires its occupied preview slot")
	}
	drain, err := s.transport.QuiesceForPreviewContinuation(s.reader, shutdownPTY{s.process.Terminal()}, s.display, s.events, deadline)
	if err != nil {
		return nil, err
	}
	proof := drain.Proof
	view := s.events.View()
	if proof == nil || !s.previewObservationHealthy() || !view.Screen.BracketedPaste ||
		proof.OutputSequence != s.events.latest.OutputSeq || geometryOfPreview(view) != slot.geometry ||
		s.transport.EditorInputGeneration() != slot.generation || proof.ObservationGapCount() != slot.gaps {
		return nil, ErrPreviewNotAttempted
	}
	return input.previewWriter(proof, false), nil
}

func (input *serviceInput) previewWriter(proof *DrainedInput, stage bool) PreviewWriter {
	s := input.service
	native := shutdownPTY{s.process.Terminal()}
	return func(bytes []byte, cutoff time.Time) (int, error) {
		if err := s.checkInputBoundary(); err != nil {
			return 0, err
		}
		ready, err := input.writer.PreviewReady(proof, s.reader, native, cutoff)
		if err != nil {
			if !errors.Is(err, errTransportDeadline) {
				s.RecordInputDiagnostic("preview_sweep", "preview readiness: "+err.Error())
			}
			return 0, ErrPreviewNotAttempted
		}
		if ready != "ready" {
			return 0, ErrPreviewNotAttempted
		}
		if err := s.checkInputBoundary(); err != nil {
			return 0, err
		}
		if stage {
			s.transport.cancelLookup()
		}
		result, err := input.writer.WritePreview(proof, native, bytes, cutoff)
		if errors.Is(err, errTransportDeadline) {
			return 0, ErrPreviewNotAttempted
		}
		return result.Bytes, err
	}
}

func (s *memberService) trackPreviewChat(view detector.View, proof *DrainedInput) error {
	input := s.input
	slot := input.preview.slot
	if slot == nil {
		input.verifiedSubmit = s.transport.ManualSubmitGeneration()
		s.InvalidatePreviewChat()
		return nil
	}
	if generation, sequence, ok := s.transport.VerifiedManualSubmit(); ok &&
		generation == s.transport.ManualSubmitGeneration() && generation > input.verifiedSubmit {
		input.verifiedSubmit = generation
		input.preview.ObserveManualSubmit(sequence)
	}
	if !input.coordinator.CanEnterPreview() || !view.CursorKnown || !view.AlternateScreenKnown || view.Screen.SynchronizedOutput {
		s.InvalidatePreviewChat()
		return nil
	}
	inspection, err := detector.InspectComposer(string(input.preview.options.Backend), view, detector.ComposerContext{
		Source: "member", Phase: "pre_submit", Operation: "prompt", FitCols: view.PaintedCols,
	})
	if err != nil || inspection.Guard != "clear" || !inspection.Observation.VerifiedNoninteraction ||
		inspection.Observation.MatchEvidence != "complete" {
		s.InvalidatePreviewChat()
		return err
	}
	return s.transport.VerifyPreviewChat(proof.OutputSequence)
}
