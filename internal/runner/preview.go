package runner

import (
	"errors"
	"fmt"
	"io"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/terminal"
	"github.com/ncruces/go-sqlite3"
)

type PreviewOptions struct {
	RecipientID         int64
	Source              string
	Backend             backend.Agent
	Framing             backend.LiteralFraming
	DatabaseURL         string
	Placement           broker.Placement
	Validate            func(conn *sqlite3.Conn) (bool, error)
	Now                 func() time.Time
	Submitted           func(*sqlite3.Conn, int64, int64, string, time.Time) error
	LookupDiagnostic    func(error)
	PreparePasteCleanup func(deadline time.Time) (PreviewWriter, error)
}

type PreviewObservation struct {
	View                                         detector.View
	ScreenSeq, EditorGeneration, ObservationGaps uint64
	Quiescent, ManualInputPending                bool
	AllowStage, AllowEnter                       bool
}

type PreviewReport struct {
	Reason      string
	MessageID   *int64
	UncertainID *int64
}

type PreviewStatus struct {
	FencedID          int64
	OccupiedID        int64
	AccountingPending bool
}

type PreviewWriter func(bytes []byte, deadline time.Time) (int, error)

var ErrPreviewNotAttempted = errors.New("preview write was not attempted")

type Preview struct {
	conn          *sqlite3.Conn
	options       PreviewOptions
	plan          backend.ComposerPlan
	target        panelock.Target
	slot          *previewSlot
	screenSeq     uint64
	fencedID      int64
	fencedAttempt *broker.PreviewAttempt
}

type previewGeometry struct {
	rows, cols, paintedCols         uint16
	alternate, alternateScreenKnown bool
}

func geometryOfPreview(view detector.View) previewGeometry {
	return previewGeometry{
		rows: view.Screen.Rows, cols: view.Screen.Cols, paintedCols: view.PaintedCols,
		alternate: view.AlternateScreenKnown && view.Screen.AlternateScreen, alternateScreenKnown: view.AlternateScreenKnown,
	}
}

type previewPhase uint8

const (
	previewAwaitEnter previewPhase = iota
	previewAwaitClear
	previewDisarmed
)

type previewSlot struct {
	head                       *previewHead
	attempt                    broker.PreviewAttempt
	literal, completedAt       string
	boundary, generation, gaps uint64
	geometry                   previewGeometry
	phase                      previewPhase
	enterAttempts              int
	pending                    bool
}

const (
	previewScalarLimit      = 512
	previewSettlementBudget = 250 * time.Millisecond
)

func NewPreview(conn *sqlite3.Conn, options PreviewOptions) (*Preview, error) {
	if conn == nil || options.RecipientID <= 0 || options.Validate == nil || options.Now == nil {
		return nil, errors.New("preview requires a connection, recipient, authority check, and clock")
	}
	if options.Source != "member" && options.Source != "director" {
		return nil, fmt.Errorf("invalid preview source %q", options.Source)
	}
	if _, ok := backend.Lookup(string(options.Backend)); !ok {
		return nil, fmt.Errorf("invalid preview backend %q", options.Backend)
	}
	plan := options.Backend.ComposerPlan("prompt")
	if options.Framing != "plain" && (options.Framing != "bracketed_paste" || plan.LiteralFraming() != "bracketed_paste") {
		return nil, errors.New("unsupported preview framing for native composer")
	}
	placement := options.Placement
	target := panelock.Target{Backend: placement.Backend, MuxSession: placement.MuxSession}
	if placement.MuxPaneID == nil || *placement.MuxPaneID == "" {
		return nil, errors.New("pane input requires a concrete placement")
	}
	target.MuxPaneID = new(*placement.MuxPaneID)
	return &Preview{conn: conn, options: options, plan: plan, target: target}, nil
}

func reportPreview(reason string, id int64) PreviewReport {
	report := PreviewReport{Reason: reason}
	if id > 0 {
		report.MessageID = &id
	}
	return report
}

func (p *Preview) fencePreview(id int64, err error) (PreviewReport, error) {
	p.fencedID = id
	return reportPreview("storage_unavailable", id), err
}

func (p *Preview) fencePreviewAttempt(slot *previewSlot, err error) (PreviewReport, error) {
	p.fencedAttempt = new(slot.attempt)
	return p.fencePreview(slot.attempt.MessageID, err)
}

func (p *Preview) Status() PreviewStatus {
	return PreviewStatus{
		FencedID: p.fencedID, OccupiedID: p.occupiedID(),
		AccountingPending: p.fencedID == 0 && p.slot != nil && p.slot.pending,
	}
}

func (p *Preview) ObserveManualSubmit(outputSequence uint64) {
	slot := p.slot
	if slot == nil || p.fencedID != 0 || outputSequence < slot.boundary {
		return
	}
	slot.phase, slot.boundary = previewAwaitClear, outputSequence
}

// RetirementEvidence supplies the attempted write for a caller that revalidates the preview's binding during retirement.
func (p *Preview) RetirementEvidence() *broker.PreviewAttempt {
	if p.fencedAttempt != nil {
		return new(*p.fencedAttempt)
	}
	if p.fencedID == 0 && p.slot != nil && p.slot.pending {
		return new(p.slot.attempt)
	}
	return nil
}

func (p *Preview) Step(obs PreviewObservation, deadline time.Time, child PreviewWriter) (PreviewReport, error) {
	if child == nil {
		return PreviewReport{}, errors.New("preview requires a child writer")
	}
	if p.fencedID != 0 {
		return reportPreview("storage_unavailable", p.fencedID), nil
	}
	stale := obs.ScreenSeq < p.screenSeq
	p.screenSeq = max(p.screenSeq, obs.ScreenSeq)
	slot := p.slot
	if slot != nil && slot.phase == previewAwaitEnter &&
		(obs.EditorGeneration != slot.generation || obs.ObservationGaps != slot.gaps || geometryOfPreview(obs.View) != slot.geometry) {
		slot.phase = previewDisarmed
	}
	if !p.options.Now().Before(deadline) {
		return reportPreview("draining", p.occupiedID()), nil
	}
	if slot != nil && slot.pending {
		return p.retryPreviewAccounting(slot, deadline)
	}
	if stale || !obs.Quiescent || obs.ManualInputPending || !obs.View.CursorKnown || !obs.View.AlternateScreenKnown || obs.View.Screen.SynchronizedOutput {
		return reportPreview("draining", p.occupiedID()), nil
	}
	if slot != nil {
		if slot.phase != previewAwaitClear || obs.ScreenSeq <= slot.boundary {
			return p.submitPreview(slot, obs, deadline, child)
		}
		cleared, err := p.emptyPreview(obs.View, "pre_submit")
		if err != nil || !cleared {
			return reportPreview("composer_busy", slot.attempt.MessageID), err
		}
		p.slot = nil
	}
	if !obs.AllowStage {
		return reportPreview("composer_busy", 0), nil
	}
	if p.options.Framing == "bracketed_paste" && !obs.View.Screen.BracketedPaste {
		return reportPreview("paste_disabled", 0), nil
	}
	empty, err := p.emptyPreview(obs.View, "admission")
	if err != nil || !empty {
		return reportPreview("composer_busy", 0), err
	}
	return p.stagePreview(obs, deadline, child)
}

func (p *Preview) occupiedID() int64 {
	if p.slot != nil {
		return p.slot.attempt.MessageID
	}
	return 0
}

func (p *Preview) emptyPreview(view detector.View, phase string) (bool, error) {
	rows, cols := p.options.Backend.ComposerMinimum()
	if view.Screen.Rows < rows || view.PaintedCols < cols {
		return false, nil
	}
	ctx := detector.ComposerContext{Source: p.options.Source, Phase: phase, Operation: "prompt", FitCols: view.PaintedCols}
	inspection, err := detector.InspectComposer(string(p.options.Backend), view, ctx)
	observation := inspection.Observation
	return inspection.Guard == "clear" && !inspection.Clipped && !inspection.Scrolled &&
		observation.Kind == "composer_empty" && observation.MatchEvidence == "complete" && observation.VerifiedNoninteraction, err
}

func (p *Preview) notificationLiteral(head *previewHead, view detector.View) (string, error) {
	envelope := fmt.Sprintf("[cafleet #%d from #%d] resume your work if something was running | ", head.message.MessageID, head.message.FromMemberID)
	fits := func(literal string) (bool, error) {
		if utf8.RuneCountInString(literal) > previewScalarLimit || len(literal) > p.plan.MaxLiteralBytes(p.options.Framing) ||
			p.options.Framing == "plain" && !p.plan.PlainLiteralAllowed(literal) {
			return false, nil
		}
		return detector.NotificationFits(string(p.options.Backend), view, p.options.Source, literal)
	}
	body := head.message.Text
	if head.event == nil && body != "" && len(body) <= previewScalarLimit*utf8.UTFMax && strings.TrimRightFunc(body, unicode.IsSpace) == body &&
		!strings.ContainsFunc(body, func(r rune) bool { return unicode.IsControl(r) || r == '\u2028' || r == '\u2029' }) {
		literal := envelope + "body: " + body
		if ok, err := fits(literal); err != nil || ok {
			return literal, err
		}
	}
	literal := envelope + "fetch"
	if ok, err := fits(literal); err != nil || !ok {
		return "", err
	}
	return literal, nil
}

func (p *Preview) stagePreview(obs PreviewObservation, deadline time.Time, child PreviewWriter) (_ PreviewReport, err error) {
	var head *previewHead
	err = p.previewTransaction(deadline, nil, func() error {
		head, err = p.selectHead()
		return err
	})
	if errors.Is(err, errPreviewAssociation) || transientPreviewStorage(err) {
		return reportPreview("storage_unavailable", 0), nil
	}
	if err != nil {
		return PreviewReport{}, err
	}
	if head == nil {
		return reportPreview("ready", 0), nil
	}
	id := head.message.MessageID
	if head.reservedAt != "" {
		return reportPreview("storage_unavailable", id), nil
	}
	literal, err := p.notificationLiteral(head, obs.View)
	if err != nil || literal == "" {
		return reportPreview("composer_too_small", id), err
	}
	frame, err := p.plan.LiteralStage(literal, p.options.Framing)
	if err != nil {
		return PreviewReport{}, err
	}
	pane, err := panelock.TryAcquirePane(p.options.DatabaseURL, p.target)
	if err != nil || pane == nil {
		return reportPreview("pane_busy", id), err
	}
	defer func() { err = errors.Join(err, releasePreviewPane(pane)) }()
	slot := &previewSlot{
		head: head, literal: literal, boundary: obs.ScreenSeq,
		generation: obs.EditorGeneration, gaps: obs.ObservationGaps, geometry: geometryOfPreview(obs.View),
		attempt: broker.PreviewAttempt{Recipient: p.options.RecipientID, MessageID: id},
	}
	if err := p.previewTransaction(deadline, pane, func() error {
		slot.attempt.ReservedAt = previewStamp(p.options.Now())
		return p.reserve(head, slot.attempt.ReservedAt)
	}); err != nil {
		switch {
		case errors.Is(err, errPreviewHead), errors.Is(err, errPreviewBinding):
			return reportPreview("draining", id), nil
		case errors.Is(err, errPreviewAssociation), transientPreviewStorage(err):
			return reportPreview("storage_unavailable", id), nil
		default:
			return reportPreview("storage_unavailable", id), err
		}
	}
	return p.writePreview(slot, pane, frame, deadline, child)
}

func (p *Preview) writePreview(slot *previewSlot, pane *panelock.PaneLock, frame []byte, deadline time.Time, child PreviewWriter) (PreviewReport, error) {
	id := slot.attempt.MessageID
	accepted := 0
	var writeErr error
	err := p.previewTransaction(deadline, pane, func() error {
		if err := p.confirmReservation(slot); err != nil {
			return err
		}
		if err := p.checkPreviewDeadline(deadline); err != nil {
			return err
		}
		slot.attempt.AttemptedAt = previewStamp(p.options.Now())
		accepted, writeErr = child(frame, deadline)
		if accepted == 0 && errors.Is(writeErr, ErrPreviewNotAttempted) {
			writeErr = nil
		}
		switch {
		case accepted < 0 || accepted > len(frame):
			return fmt.Errorf("preview writer returned invalid byte count %d", accepted)
		case accepted == len(frame):
			slot.completedAt = previewStamp(p.options.Now())
			return p.settle(slot, "sent", slot.completedAt)
		case accepted == 0:
			return p.settle(slot, "queued", "")
		default:
			return p.settle(slot, "uncertain", slot.attempt.AttemptedAt)
		}
	})
	if accepted == len(frame) {
		p.slot = slot
		if err == nil {
			return reportPreview("ready", id), writeErr
		}
		if transientPreviewStorage(err) && p.conn.GetAutocommit() {
			slot.pending = true
			return reportPreview("accounting_pending", id), writeErr
		}
		return p.fencePreviewAttempt(slot, errors.Join(writeErr, err))
	}
	if accepted > 0 && accepted < len(frame) {
		slot.phase = previewDisarmed
		p.slot = slot
		if writeErr == nil {
			writeErr = io.ErrShortWrite
		}
		if p.options.Framing == "bracketed_paste" && p.conn.GetAutocommit() {
			writeErr = errors.Join(writeErr, p.finishPreviewPaste(pane, frame, accepted, deadline))
		}
		if err != nil {
			return p.fencePreviewAttempt(slot, errors.Join(writeErr, err))
		}
		report := reportPreview("ready", id)
		report.UncertainID = report.MessageID
		return report, writeErr
	}
	if err != nil {
		if accepted == 0 && p.conn.GetAutocommit() {
			settleErr := p.previewTransaction(p.options.Now().Add(previewSettlementBudget), pane, func() error {
				return p.settle(slot, "queued", "")
			})
			if settleErr == nil {
				if transientPreviewStorage(err) {
					return reportPreview("draining", id), writeErr
				}
				if errors.Is(err, errPreviewAssociation) {
					return reportPreview("storage_unavailable", id), writeErr
				}
				return reportPreview("storage_unavailable", id), errors.Join(writeErr, err)
			}
			err = errors.Join(err, settleErr)
		}
		if accepted != 0 {
			return p.fencePreviewAttempt(slot, errors.Join(writeErr, err))
		}
		return p.fencePreview(id, errors.Join(writeErr, err))
	}
	return reportPreview("draining", id), writeErr
}

func (p *Preview) finishPreviewPaste(pane *panelock.PaneLock, frame []byte, accepted int, deadline time.Time) error {
	if accepted < len(terminal.PasteStart) {
		return errors.New("interrupted paste opening marker")
	}
	prepare := p.options.PreparePasteCleanup
	if prepare == nil {
		return errors.New("preview paste cleanup requires fresh write authority")
	}
	closing := terminal.PasteEnd[max(0, accepted-(len(frame)-len(terminal.PasteEnd))):]
	for len(closing) != 0 {
		if err := p.checkPreviewDeadline(deadline); err != nil {
			return err
		}
		writer, err := prepare(deadline)
		if err != nil {
			return err
		}
		if writer == nil {
			return errors.New("paste cleanup requires a prepared writer")
		}
		var written int
		err = p.previewTransaction(deadline, pane, func() error {
			var err error
			written, err = writer([]byte(closing), deadline)
			if written < 0 || written > len(closing) {
				return fmt.Errorf("paste cleanup writer returned invalid byte count %d", written)
			}
			if err != nil {
				return err
			}
			if written == 0 {
				return errors.New("closing bracketed paste made no progress")
			}
			return nil
		})
		if err != nil {
			return err
		}
		closing = closing[written:]
	}
	return nil
}

func (p *Preview) retryPreviewAccounting(slot *previewSlot, deadline time.Time) (_ PreviewReport, err error) {
	id := slot.attempt.MessageID
	pane, err := panelock.TryAcquirePane(p.options.DatabaseURL, p.target)
	if err != nil {
		return p.fencePreviewAttempt(slot, err)
	}
	if pane == nil {
		return reportPreview("accounting_pending", id), nil
	}
	defer func() { err = errors.Join(err, releasePreviewPane(pane)) }()
	err = p.previewTransaction(deadline, pane, func() error {
		recorded, err := p.confirmRecorded(slot)
		if err != nil || recorded {
			return err
		}
		if err := p.confirmReservation(slot); err != nil {
			return err
		}
		return p.settle(slot, "sent", slot.completedAt)
	})
	if err != nil {
		if transientPreviewStorage(err) && p.conn.GetAutocommit() {
			return reportPreview("accounting_pending", id), nil
		}
		return p.fencePreviewAttempt(slot, err)
	}
	slot.pending = false
	return reportPreview("ready", id), nil
}

func (p *Preview) submitPreview(slot *previewSlot, obs PreviewObservation, deadline time.Time, child PreviewWriter) (_ PreviewReport, err error) {
	id := slot.attempt.MessageID
	if slot.phase != previewAwaitEnter || obs.ScreenSeq <= slot.boundary {
		return reportPreview("composer_busy", id), nil
	}
	comparison, err := detector.CompareNotification(string(p.options.Backend), obs.View, p.options.Source, slot.literal)
	if err != nil {
		return reportPreview("composer_busy", id), err
	}
	if comparison == "contradicts" || comparison == "trailing_newline" {
		slot.phase = previewDisarmed
	}
	if comparison != "complete" || !obs.AllowEnter {
		return reportPreview("composer_busy", id), nil
	}
	if p.options.Framing == "bracketed_paste" && !obs.View.Screen.BracketedPaste {
		return reportPreview("paste_disabled", id), nil
	}
	pane, err := panelock.TryAcquirePane(p.options.DatabaseURL, p.target)
	if err != nil || pane == nil {
		return reportPreview("pane_busy", id), err
	}
	defer func() { err = errors.Join(err, releasePreviewPane(pane)) }()
	var writeErr, lookupErr error
	reason := "ready"
	err = p.previewTransaction(deadline, pane, func() error {
		recorded, err := p.confirmRecorded(slot)
		if err != nil {
			return err
		}
		if !recorded {
			return errPreviewReservation
		}
		if err := p.checkPreviewDeadline(deadline); err != nil {
			return err
		}
		bytes := p.plan.Submit()
		var n int
		n, writeErr = child(bytes, deadline)
		if n == 0 && errors.Is(writeErr, ErrPreviewNotAttempted) {
			writeErr = nil
			reason = "draining"
			return nil
		}
		slot.enterAttempts++
		switch {
		case n == len(bytes):
			slot.phase, slot.boundary = previewAwaitClear, obs.ScreenSeq
			if p.options.Submitted != nil {
				lookupErr = p.options.Submitted(p.conn, p.options.RecipientID, id, slot.literal, p.options.Now())
			}
		case n == 0 && writeErr == nil:
			if slot.enterAttempts == 2 {
				slot.phase = previewDisarmed
			}
		default:
			slot.phase = previewDisarmed
			if n < 0 || n > len(bytes) {
				writeErr = errors.Join(writeErr, fmt.Errorf("preview Enter writer returned invalid byte count %d", n))
			}
		}
		return nil
	})
	if lookupErr != nil && p.options.LookupDiagnostic != nil {
		p.options.LookupDiagnostic(lookupErr)
	}
	if err != nil {
		if transientPreviewStorage(err) && p.conn.GetAutocommit() {
			return reportPreview("storage_unavailable", id), writeErr
		}
		return p.fencePreview(id, errors.Join(writeErr, err))
	}
	return reportPreview(reason, id), writeErr
}

func releasePreviewPane(pane *panelock.PaneLock) error {
	return errors.Join(pane.Release(), pane.Close())
}
