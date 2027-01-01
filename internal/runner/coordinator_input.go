package runner

import (
	"bytes"
	"errors"
	"reflect"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
)

const (
	coordinatorAttemptWindow = 5 * time.Second
	coordinatorDraftWindow   = time.Second
	coordinatorConfirmWindow = 2 * time.Second
	coordinatorWriteReserve  = 250 * time.Millisecond
)

type coordinatorAttempt struct {
	input                  coordinatorInput
	expires, draftBy       time.Time
	verifyBy               time.Time
	offer, submit          []byte
	offset                 int
	stage                  string
	outputSequence         uint64
	human, resize, gaps    uint64
	verification, accepted bool
	stop                   broker.StopCause
}

func (a *coordinatorAttempt) deferred() bool { return a.input.receipt.DeferredAt != nil }

func earlierCoordinatorDeadline(a, b time.Time) time.Time {
	if !b.IsZero() && (a.IsZero() || b.Before(a)) {
		return b
	}
	return a
}

func (c *InputCoordinator) Advance(turn CoordinatorTurn, deadline time.Time) (reply *control.InputReply, err error) {
	if !c.options.Now().Before(deadline) && (c.permission != nil || c.active != nil && !c.active.deferred()) {
		return c.PendingAttemptFailed(deadline, errTransportDeadline)
	}
	err = c.withBudget(deadline, func() error {
		var err error
		switch {
		case c.permission != nil:
			reply, err = c.advancePermission(turn, deadline)
		case c.active != nil:
			reply, err = c.advanceInput(turn, deadline)
		case len(c.queue) != 0 && !turn.Observation.PreviewOccupied:
			if err = c.startDeferred(turn, deadline); err == nil && c.active != nil {
				reply, err = c.advanceInput(turn, deadline)
			}
		}
		return err
	})
	return reply, err
}

func (c *InputCoordinator) startDeferred(turn CoordinatorTurn, deadline time.Time) error {
	blocked, err := broker.HasUnresolvedOrdinaryAttempt(c.conn, c.options.Run.RunID)
	if err != nil || blocked {
		return err
	}
	if c.reconciliation != nil || c.closing || c.deferredFailure || c.writer.ValidateComposer(turn.Proof, deadline) != nil {
		return nil
	}
	view, ok := c.currentComposerView(turn)
	if !ok {
		return nil
	}
	head := c.queue[0]
	inspection, err := c.inspectComposer(view, head.receipt.Kind, nil)
	if err != nil || !emptyCoordinatorComposer(inspection) {
		return err
	}
	if err := c.checkOwner(); err != nil {
		return err
	}
	current, err := broker.GetInput(c.conn, head.receipt.InputID)
	if err != nil {
		return err
	}
	if !reflect.DeepEqual(current, head.receipt) {
		if current.State == "settled" && sameCoordinatorInput(current, head.receipt) {
			c.popQueue()
			return nil
		}
		return errors.New("deferred receipt changed before its attempt")
	}
	if err := c.checkDeadline(deadline); err != nil {
		return err
	}
	plan := c.agent.ComposerPlan(backend.ComposerOperation(head.receipt.Kind))
	if reason := c.plainLimit(plan, view, head.literal); reason != "" {
		change := broker.DeferredChange{Kind: broker.DeferredSettle, Reason: "plain_input_limit"}
		if _, err := change.Apply(c.conn, c.options.Run.Owner(), head.receipt); err != nil {
			return err
		}
		c.popQueue()
		return nil
	}
	change := broker.DeferredChange{Kind: broker.DeferredBegin}
	receipt, err := change.Apply(c.conn, c.options.Run.Owner(), head.receipt)
	if err != nil {
		return err
	}
	head.receipt = receipt
	c.popQueue()
	c.active = &coordinatorAttempt{input: head, expires: c.options.Now().Add(coordinatorAttemptWindow)}
	return nil
}

func (c *InputCoordinator) popQueue() {
	c.queue[0] = coordinatorInput{}
	c.queue = c.queue[1:]
}

func sameCoordinatorInput(a, b broker.InputOperation) bool {
	return a.InputID == b.InputID && a.RunID == b.RunID && a.OperationKey == b.OperationKey &&
		a.Kind == b.Kind && a.PayloadDigest == b.PayloadDigest && a.CreatedAt == b.CreatedAt
}

func (c *InputCoordinator) currentComposerView(turn CoordinatorTurn) (detector.View, bool) {
	view := turn.Observation.View
	current := c.options.Transport.Snapshot().Screen
	return view, !current.SynchronizedOutput && reflect.DeepEqual(current, view.Screen)
}

func (c *InputCoordinator) inspectComposer(view detector.View, kind broker.InputKind, expected []string) (detector.ComposerInspection, error) {
	if view.PaintedCols == 0 {
		return detector.ComposerInspection{}, nil
	}
	rows, cols := c.agent.ComposerMinimum()
	if view.Screen.Rows < rows || view.Screen.Cols < cols || !view.CursorKnown || view.Screen.SynchronizedOutput {
		return detector.ComposerInspection{}, nil
	}
	phase := "admission"
	if expected != nil {
		phase = "pre_submit"
	}
	return detector.InspectComposer(string(c.agent), view, detector.ComposerContext{
		Source: "member", Phase: phase, Operation: string(kind), FitCols: min(view.PaintedCols, view.Screen.Cols), ExpectedChunks: expected,
	})
}

func emptyCoordinatorComposer(inspection detector.ComposerInspection) bool {
	return inspection.Guard == "clear" && inspection.Observation.Kind == "composer_empty" &&
		inspection.Observation.VerifiedNoninteraction && !inspection.Clipped && !inspection.Scrolled
}

func (c *InputCoordinator) plainLimit(plan backend.ComposerPlan, view detector.View, literal string) string {
	if plan.LiteralFraming() == "bracketed_paste" && view.Screen.BracketedPaste || plan.PlainLiteralAllowed(literal) {
		return ""
	}
	return plan.PlainLimitRefusal(literal)
}

func (c *InputCoordinator) advanceInput(turn CoordinatorTurn, deadline time.Time) (*control.InputReply, error) {
	a := c.active
	if err := c.checkOwner(); err != nil {
		return nil, err
	}
	if a.stop != "" || a.accepted {
		return c.finishInput(deadline)
	}
	cutoff, expired := a.boundary()
	if !c.options.Now().Before(cutoff) {
		a.stop = expired
	} else if c.closing {
		a.stop = "runner_stopped"
	}
	if a.stop != "" {
		return c.finishInput(deadline)
	}
	writeBy := earlierCoordinatorDeadline(deadline, cutoff)
	transport := c.options.Transport
	if transport.ValidateInputProof(turn.Proof, writeBy) != nil || turn.Observation.PreviewOccupied {
		return nil, nil
	}
	proof := turn.Proof
	if a.stage != "" && (a.human != proof.HumanGeneration || a.resize != proof.ResizeGeneration() || a.gaps != proof.ObservationGapCount()) {
		a.stop = "composer_unreadable"
		if a.verification {
			a.stop = "submit_unconfirmed"
		}
		return c.finishInput(deadline)
	}
	view, ok := c.currentComposerView(turn)
	if !ok {
		return nil, nil
	}
	if a.verification {
		if !proof.ObservesChildOutputAfter(a.outputSequence) {
			return nil, nil
		}
		inspection, err := c.inspectComposer(view, a.input.receipt.Kind, nil)
		if err != nil || !emptyCoordinatorComposer(inspection) || c.writer.ValidateComposer(proof, writeBy) != nil {
			return nil, err
		}
		a.accepted = true
		return c.finishInput(earlierCoordinatorDeadline(deadline, a.verifyBy))
	}
	if !a.draftBy.IsZero() {
		if !proof.ObservesChildOutputAfter(a.outputSequence) {
			return nil, nil
		}
		chunks := []string{a.input.literal}
		if a.input.receipt.Kind == "exec" {
			chunks = []string{"! ", a.input.literal}
		}
		inspection, err := c.inspectComposer(view, a.input.receipt.Kind, chunks)
		if err != nil {
			return nil, err
		}
		switch {
		case inspection.Guard == "interaction":
			a.stop = "interaction_open"
		case inspection.Clipped || inspection.Scrolled || inspection.Comparison == "partial":
			a.stop = "composer_clipped"
		case inspection.Comparison == "contradicts" || inspection.Comparison == "literal_with_trailing_newline":
			a.stop = "literal_mismatch"
		case inspection.Guard != "clear" || inspection.Comparison != "complete":
			return nil, nil
		}
		if a.stop != "" {
			return c.finishInput(deadline)
		}
		return c.writeInput(turn, a.submit, earlierCoordinatorDeadline(writeBy, a.draftBy), deadline, true)
	}
	if a.offset == 0 {
		if c.writer.ValidateComposer(proof, writeBy) != nil {
			return nil, nil
		}
		inspection, err := c.inspectComposer(view, a.input.receipt.Kind, nil)
		if err != nil || !emptyCoordinatorComposer(inspection) {
			return nil, err
		}
		plan := c.agent.ComposerPlan(backend.ComposerOperation(a.input.receipt.Kind))
		if c.plainLimit(plan, view, a.input.literal) != "" {
			a.stop = "composer_unreadable"
			return c.finishInput(deadline)
		}
		framing := plan.LiteralFraming()
		if !view.Screen.BracketedPaste {
			framing = "plain"
		}
		stages, err := plan.Stages(a.input.literal, framing)
		if err != nil {
			return nil, err
		}
		a.offer, a.submit = stages[0], stages[1]
	} else if proof.ObservesChildOutputAfter(a.outputSequence) {
		// A redraw before the complete literal breaks the continuation's observed boundary.
		a.stop = "short_write"
		return c.finishInput(deadline)
	}
	return c.writeInput(turn, a.offer[a.offset:], writeBy, deadline, false)
}

func (c *InputCoordinator) writeInput(turn CoordinatorTurn, offered []byte, cutoff, deadline time.Time, submit bool) (reply *control.InputReply, err error) {
	a := c.active
	if turn.Outer == nil || turn.Native == nil {
		return nil, errors.New("input write requires outer and native endpoints")
	}
	guard := &coordinatorWriteGuard{coordinator: c, turn: turn, attempt: a, offered: offered, cutoff: cutoff, submit: submit}
	// Hold the ownership transaction until the nonblocking native offer has returned.
	tx, err := c.conn.BeginImmediate()
	if err != nil {
		return nil, err
	}
	_, writeErr := c.writer.WriteProgrammatic(turn.Native, offered, guard, earlierCoordinatorDeadline(deadline, a.expires))
	if err := tx.Rollback(); err != nil {
		if guard.possible {
			a.stop = "write_failed"
			if a.stage == "" {
				a.stage = "unknown"
			}
		}
		return nil, errors.Join(writeErr, err)
	}
	if !guard.possible {
		if errors.Is(writeErr, errCoordinatorDrainChanged) || errors.Is(writeErr, errTransportDeadline) || errors.Is(writeErr, ErrPreviewNotAttempted) {
			return nil, nil
		}
		return nil, writeErr
	}
	if writeErr != nil {
		switch {
		case a.verification:
			a.stop = "submit_unconfirmed"
		case errors.Is(writeErr, errTransportDeadline):
			a.stop = "deadline_expired"
		default:
			a.stop = "write_failed"
		}
		reply, err = c.finishInput(deadline)
		return reply, errors.Join(writeErr, err)
	}
	return nil, nil
}

func (c *InputCoordinator) finishInput(deadline time.Time) (*control.InputReply, error) {
	a := c.active
	if err := c.checkDeadline(deadline); err != nil {
		return nil, err
	}
	owner, prior := c.options.Run.Owner(), a.input.receipt
	var input broker.InputOperation
	var err error
	switch {
	case a.accepted:
		input, err = broker.RecordInputState(c.conn, owner, prior.InputID, "in_progress", "accepted")
	case a.stage != "":
		input, err = broker.RecordInputUncertain(c.conn, owner, prior.InputID, a.stop)
	case a.deferred():
		change := broker.DeferredChange{Kind: broker.DeferredSettle, Reason: string(a.stop)}
		input, err = change.Apply(c.conn, owner, prior)
	default:
		input, err = broker.RecordInputState(c.conn, owner, prior.InputID, "in_progress", "ready")
	}
	if err != nil {
		return nil, err
	}
	reply := c.submission(input, a)
	c.last, c.active = reply.Submission, nil
	if a.deferred() {
		return nil, nil
	}
	return reply, nil
}

var errCoordinatorDrainChanged = errors.New("input drain changed before the native offer")

type coordinatorWriteGuard struct {
	coordinator *InputCoordinator
	turn        CoordinatorTurn
	attempt     *coordinatorAttempt
	offered     []byte
	cutoff      time.Time
	submit      bool
	possible    bool
}

func (g *coordinatorWriteGuard) BeginWrite(transport *Transport, offered []byte, deadline time.Time) (time.Time, error) {
	c := g.coordinator
	if c.active != g.attempt || transport != c.options.Transport || len(offered) == 0 || !bytes.Equal(g.offered, offered) {
		return time.Time{}, errors.New("native offer does not match its retained input stage")
	}
	if err := c.checkOwner(); err != nil {
		return time.Time{}, err
	}
	pinned := g.attempt.input.receipt
	current, err := broker.GetInput(c.conn, pinned.InputID)
	if err != nil {
		return time.Time{}, err
	}
	if pinned.State != "in_progress" || !reflect.DeepEqual(pinned, current) {
		return time.Time{}, errors.New("native offer no longer owns its reserved receipt")
	}
	cutoff := earlierCoordinatorDeadline(g.cutoff, deadline)
	proof := g.turn.Proof
	if err := transport.ValidateInputProof(proof, cutoff); err != nil {
		return time.Time{}, errors.Join(errCoordinatorDrainChanged, err)
	}
	if !g.submit && g.attempt.offset == 0 {
		if err := c.writer.ValidateComposer(proof, cutoff); err != nil {
			return time.Time{}, errors.Join(errCoordinatorDrainChanged, err)
		}
	}
	status, err := transport.PollPreviewOuter(g.turn.Outer, cutoff)
	if err == nil && status == "quiet" {
		status, err = transport.PollPreviewChild(g.turn.Native, cutoff)
	}
	if err != nil {
		return time.Time{}, err
	}
	if status != "quiet" {
		return time.Time{}, errCoordinatorDrainChanged
	}
	if c.validateBoundary != nil {
		if err := c.validateBoundary(); err != nil {
			return time.Time{}, err
		}
	}
	return cutoff, transport.ValidateInputProof(proof, cutoff)
}

func (g *coordinatorWriteGuard) MarkIOPossible() { g.possible = true }

func (g *coordinatorWriteGuard) RecordWriteResult(written int, writeErr error, offered int) error {
	a := g.attempt
	if !g.possible || offered != len(g.offered) || written < 0 || written > offered {
		a.stage = "unknown"
		return errors.New("native input result does not match its offered stage")
	}
	if written == 0 && (writeErr == nil || errors.Is(writeErr, syscall.EAGAIN) ||
		errors.Is(writeErr, syscall.EWOULDBLOCK) || errors.Is(writeErr, syscall.EINTR)) {
		return nil
	}
	proof := g.turn.Proof
	a.outputSequence = proof.OutputSequence
	a.human, a.resize, a.gaps = proof.HumanGeneration, proof.ResizeGeneration(), proof.ObservationGapCount()
	if written == 0 {
		if a.stage == "" {
			a.stage = "unknown"
		}
		return nil
	}
	a.stage = "partial"
	if g.submit && written == offered {
		a.stage, a.verification = "submitted", true
		a.verifyBy = earlierCoordinatorDeadline(a.expires, g.coordinator.options.Now().Add(coordinatorConfirmWindow))
	} else if !g.submit {
		a.offset += written
		if a.offset == len(a.offer) {
			a.draftBy = earlierCoordinatorDeadline(a.expires, g.coordinator.options.Now().Add(coordinatorDraftWindow))
		}
	}
	return nil
}

func (g *coordinatorWriteGuard) WritesComposerLiteral() bool { return !g.submit }
func (g *coordinatorWriteGuard) Deferred() bool              { return g.attempt.deferred() }
