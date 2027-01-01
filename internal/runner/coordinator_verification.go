package runner

import (
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
)

const bareComposerConfirmation = 50 * time.Millisecond

type submissionEvidence struct {
	draftObstacle broker.StopCause
	episodeBefore int64
	bare          *bareComposerEvidence
}

type bareComposerEvidence struct {
	geometry bareComposerGeometry
	since    time.Time
}

type bareComposerGeometry struct {
	layout                               string
	rows, cols, paintedCols, top, bottom uint16
}

func (c *InputCoordinator) verifyStagedLiteral(turn CoordinatorTurn, view detector.View, cutoff, deadline time.Time) (*control.InputReply, error) {
	attempt := c.active
	if !turn.Proof.ObservesChildOutputAfter(attempt.outputSequence) {
		return nil, nil
	}
	kind := attempt.input.receipt.Kind
	inspection, err := c.inspectComposer(view, kind, coordinatorChunks(kind, attempt.input.literal))
	if err != nil {
		return nil, err
	}
	switch inspection.Guard {
	case "interaction":
		attempt.stop = "interaction_open"
		if turn.Proof.health.Eligibility == "hold:candidate" {
			attempt.stop = "interaction_candidate"
		}
	case "menu":
		attempt.stop = "composer_unreadable"
	}
	if attempt.stop != "" {
		return c.stopWithPasteClose(deadline)
	}
	attempt.submission.draftObstacle = stagedLiteralObstacle(inspection)
	if attempt.submission.draftObstacle != "" {
		return nil, nil
	}
	return c.writeInput(turn, attempt.submit, cutoff, deadline, coordinatorSubmit)
}

func stagedLiteralObstacle(inspection detector.ComposerInspection) broker.StopCause {
	switch {
	case inspection.Guard != "clear":
		return "composer_unreadable"
	case inspection.Clipped || inspection.Scrolled || inspection.Comparison == "partial" ||
		inspection.Comparison == "complete" && !inspection.Fits:
		return "composer_clipped"
	case inspection.Comparison == "contradicts" || inspection.Comparison == "literal_with_trailing_newline":
		return "literal_mismatch"
	case inspection.Comparison == "complete":
		return ""
	default:
		return "composer_unreadable"
	}
}

func (c *InputCoordinator) verifySubmission(turn CoordinatorTurn, view detector.View, deadline time.Time) (*control.InputReply, error) {
	attempt := c.active
	proof := turn.Proof
	if !proof.ObservesChildOutputAfter(attempt.outputSequence) {
		attempt.submission.bare = nil
		return nil, nil
	}
	inspection, err := c.inspectComposer(view, attempt.input.receipt.Kind, nil)
	if err != nil {
		attempt.submission.bare = nil
		return nil, err
	}
	evidence := inspection.Submission
	confirmed := false
	switch {
	// A verified interaction can own the cursor while the separate editor is structurally empty.
	case attempt.submission.newDisjointInteraction(turn, inspection) &&
		(evidence.StructuralBare || evidence.Occupancy == "empty" || evidence.Occupancy == "suggestion"):
		confirmed = true
	case inspection.Guard == "clear" && evidence.Occupancy == "suggestion" &&
		c.writer.ValidateComposer(proof, deadline) == nil:
		confirmed = true
	case inspection.Guard == "clear" && evidence.Occupancy == "empty" && evidence.StructuralBare &&
		c.writer.ValidateComposer(proof, deadline) == nil:
		geometry := bareComposerGeometry{layout: evidence.Layout, rows: view.Screen.Rows, cols: view.Screen.Cols,
			paintedCols: view.PaintedCols, top: evidence.EditableTop, bottom: evidence.EditableBottom}
		now := c.options.Now()
		if bare := attempt.submission.bare; bare != nil && bare.geometry == geometry {
			confirmed = now.Sub(bare.since) >= bareComposerConfirmation
		} else {
			attempt.submission.bare = &bareComposerEvidence{geometry: geometry, since: now}
		}
	default:
		attempt.submission.bare = nil
	}
	if !confirmed || !c.options.Now().Before(deadline) {
		return nil, nil
	}
	attempt.accepted = true
	return c.finishInput(deadline)
}

func currentSubmissionEpisode(ordered *ObservationController) int64 {
	if ordered != nil {
		if episode, _, active := ordered.ActiveEpisode(); active {
			return episode
		}
	}
	return 0
}

func (e submissionEvidence) newDisjointInteraction(turn CoordinatorTurn, inspection detector.ComposerInspection) bool {
	ordered := turn.Observation.Ordered
	proof := turn.Proof
	if !inspection.Submission.DisjointInteraction || ordered == nil ||
		!ordered.order.seen || ordered.order.seq != proof.OutputSequence ||
		proof.health.Visibility != "visible" || proof.health.Eligibility != "hold:interaction" {
		return false
	}
	episode, class, active := ordered.ActiveEpisode()
	return active && episode > e.episodeBefore && string(class) == inspection.Observation.Kind
}
