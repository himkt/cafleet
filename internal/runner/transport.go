package runner

import (
	"bytes"
	"errors"
	"io"
	"math"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/terminal"
)

const (
	transportRoundLimit = 8
	transportReadLimit  = 16384
	replyPrefixBound    = 100 * time.Millisecond
)

var errTransportDeadline = errors.New("operation exceeded its deadline")

func IsTransportDeadline(err error) bool { return errors.Is(err, errTransportDeadline) }

type TransportLimits struct{ InputBytes, DisplayBytes, BytesPerTick int }

type TransportProgress struct {
	ChildEOF, OuterEOF         bool
	HumanBytes, ForwardedBytes int
}

type TransportSnapshot struct {
	OutputSequence uint64
	Screen         screen.Snapshot
}

type TransportDisplay interface {
	io.Writer
	Flush() error
}

type TransportObserver interface {
	Observe(TransportSnapshot) error
	InputHealth() control.ObservationHealth
}

type InputDrain struct {
	Proof   *DrainedInput
	Blocker string
}

type DrainedInput struct {
	HumanGeneration, PointerGeneration, OutputSequence uint64
	owner                                              *Transport
	turn, childSequence, resizeGeneration              uint64
	acquiredAt                                         time.Time
	health                                             control.ObservationHealth
}

func (proof *DrainedInput) AcquiredAt() time.Time       { return proof.acquiredAt }
func (proof *DrainedInput) ResizeGeneration() uint64    { return proof.resizeGeneration }
func (proof *DrainedInput) ObservationGapCount() uint64 { return proof.health.GapCount }
func (proof *DrainedInput) ObservesChildOutputAfter(boundary uint64) bool {
	return proof.childSequence == proof.OutputSequence && proof.childSequence > boundary
}

type outputBoundary struct {
	sequence uint64
	known    bool
}

type pendingManualSubmit struct{ end, generation uint64 }

type Transport struct {
	model      *screen.Model
	limits     TransportLimits
	now        func() time.Time
	rows, cols uint16

	input, display, pendingObservation []byte
	retryObservation                   bool
	childEOF, outerEOF                 bool

	sequence, childSequence, resizeGeneration, turn uint64
	humanGeneration, pointerGeneration              uint64
	editorInputGeneration                           uint64
	inputReceived, inputForwarded                   uint64
	classifier                                      terminal.InputClassifier
	lastPrefixByte                                  time.Time
	manualQueued                                    bool
	manualOutput, escapeOutput, previewChat         outputBoundary
	manualSubmitKey, manualSubmitPrefix             []byte
	manualSubmitGeneration                          uint64
	pendingSubmits                                  []pendingManualSubmit
	verifiedSubmit, verifiedSubmitOutput            uint64
	latestInputProof                                *DrainedInput
	composerLiteral                                 outputBoundary
	lookup                                          interface {
		Poll(time.Time)
		Cancel()
	}
}

func NewTransport(model *screen.Model, limits TransportLimits, now func() time.Time) (*Transport, error) {
	if model == nil || now == nil {
		return nil, errors.New("transport requires a screen model and clock")
	}
	if min(limits.InputBytes, limits.DisplayBytes, limits.BytesPerTick) <= 0 {
		return nil, errors.New("transport limits must be positive")
	}
	size := model.Snapshot()
	return &Transport{model: model, limits: limits, now: now, rows: size.Rows, cols: size.Cols}, nil
}

func (t *Transport) Snapshot() TransportSnapshot {
	return TransportSnapshot{OutputSequence: t.sequence, Screen: t.model.Snapshot()}
}

func (t *Transport) PendingInputBytes() int         { return len(t.input) }
func (t *Transport) PendingDisplayBytes() int       { return len(t.display) }
func (t *Transport) HumanGeneration() uint64        { return t.humanGeneration }
func (t *Transport) PointerGeneration() uint64      { return t.pointerGeneration }
func (t *Transport) EditorInputGeneration() uint64  { return t.editorInputGeneration }
func (t *Transport) ResizeGeneration() uint64       { return t.resizeGeneration }
func (t *Transport) ManualSubmitGeneration() uint64 { return t.manualSubmitGeneration }

func (t *Transport) observationComplete() bool {
	return !t.retryObservation && len(t.pendingObservation) == 0
}

func (t *Transport) ManualInputPending() bool {
	paste := t.classifier.PasteState()
	escapeResolved := paste.Phase == terminal.PasteOpening && paste.Matched == 1 &&
		(len(t.manualSubmitPrefix) == 0 || bytes.Equal(t.manualSubmitPrefix, []byte{0x1b})) &&
		t.escapeOutput.known && t.childSequence > t.escapeOutput.sequence
	return t.outerEOF || len(t.input) > 0 || t.classifier.HasPendingPrefix() || paste.Phase == terminal.PasteActive ||
		(!escapeResolved && (paste.Phase != terminal.PasteOutside || len(t.manualSubmitPrefix) > 0))
}

func (t *Transport) PreviewScreenCurrent() bool {
	return t.childSequence == t.sequence && (!t.manualOutput.known || t.childSequence > t.manualOutput.sequence)
}

func (t *Transport) SetLookup(lookup interface {
	Poll(time.Time)
	Cancel()
}) {
	t.lookup = lookup
}

func (t *Transport) cancelLookup() {
	if t.lookup != nil {
		t.lookup.Cancel()
	}
}

func (t *Transport) markComposerLiteralWrite() {
	t.composerLiteral = outputBoundary{t.sequence, true}
}

func (t *Transport) ComposerLiteralBlocksPreview(proof *DrainedInput, verifiedEmpty bool, deadline time.Time) bool {
	if t.composerLiteral.known && verifiedEmpty && t.PreviewScreenCurrent() &&
		t.ValidateInputProof(proof, deadline) == nil && proof.ObservesChildOutputAfter(t.composerLiteral.sequence) {
		t.composerLiteral = outputBoundary{}
	}
	return t.composerLiteral.known
}

func (t *Transport) SetManualSubmitKey(key []byte) error {
	if len(key) == 0 || len(t.manualSubmitKey) != 0 {
		return errors.New("transport requires one nonempty manual submit key")
	}
	t.manualSubmitKey = bytes.Clone(key)
	t.InvalidateInputDrain()
	return nil
}

func (t *Transport) VerifyPreviewChat(sequence uint64) error {
	if sequence != t.sequence || !t.observationComplete() {
		return errors.New("preview chat observation is stale")
	}
	t.previewChat = outputBoundary{sequence, true}
	return nil
}

func (t *Transport) InvalidatePreviewChat() { t.previewChat = outputBoundary{} }

func (t *Transport) VerifiedManualSubmit() (generation, outputSequence uint64, ok bool) {
	return t.verifiedSubmit, t.verifiedSubmitOutput, t.verifiedSubmit != 0
}

func (t *Transport) Resize(native interface{ Resize(rows, cols uint16) error }, rows, cols uint16) error {
	if rows == t.rows && cols == t.cols {
		return nil
	}
	t.InvalidateInputDrain()
	if rows == 0 || cols == 0 {
		return errors.New("terminal dimensions must be positive")
	}
	sequence := advanceTransportCounter(t.sequence, 1)
	resize := advanceTransportCounter(t.resizeGeneration, 1)
	if err := native.Resize(rows, cols); err != nil {
		return err
	}
	if err := t.model.Resize(rows, cols); err != nil {
		return err
	}
	t.rows, t.cols = rows, cols
	t.sequence, t.resizeGeneration = sequence, resize
	return nil
}

func advanceTransportCounter(counter, delta uint64) uint64 {
	if delta > math.MaxUint64-counter {
		panic("transport counter exceeds uint64")
	}
	return counter + delta
}

func (t *Transport) InvalidateInputDrain() {
	t.turn = advanceTransportCounter(t.turn, 1)
	t.latestInputProof = nil
}

func (t *Transport) CurrentInputProof(deadline time.Time) *DrainedInput {
	proof := t.latestInputProof
	if t.ValidateInputProof(proof, deadline) != nil || proof.PointerGeneration != t.pointerGeneration {
		return nil
	}
	return new(*proof)
}

func (t *Transport) checkDeadline(deadline time.Time) error {
	if !deadline.IsZero() && !t.now().Before(deadline) {
		return errTransportDeadline
	}
	return nil
}

func observationBlocker(health control.ObservationHealth) string {
	if health.Degraded {
		if health.Diagnostic != nil {
			return "observation degraded: " + *health.Diagnostic
		}
		return "observation degraded"
	}
	if health.PendingCount != 0 {
		return "observation transitions pending"
	}
	if health.Diagnostic != nil || health.WriterDiagnostic != nil || health.GapOpenSince != nil ||
		(health.Eligibility == "composer_empty" && health.Visibility != "not_visible") {
		return "observation drain is not healthy"
	}
	return ""
}

func (t *Transport) ValidateInputProof(proof *DrainedInput, deadline time.Time) error {
	if deadline.IsZero() {
		return errTransportDeadline
	}
	if err := t.checkDeadline(deadline); err != nil {
		return err
	}
	if proof == nil || proof.owner != t || proof.turn != t.turn || proof.HumanGeneration != t.humanGeneration ||
		proof.OutputSequence != t.sequence || proof.resizeGeneration != t.resizeGeneration {
		return errors.New("input drain binding changed")
	}
	if !t.observationComplete() || t.ManualInputPending() || t.childEOF || len(t.display) >= t.limits.DisplayBytes {
		return errors.New("input transport is no longer quiescent")
	}
	if observationBlocker(proof.health) != "" {
		return errors.New("observation drain is not healthy")
	}
	return nil
}

func (t *Transport) ConsumeInputProof(proof *DrainedInput, deadline time.Time) error {
	if err := t.ValidateInputProof(proof, deadline); err != nil {
		return err
	}
	t.InvalidateInputDrain()
	return nil
}

type transportRead struct {
	data                    []byte
	quiet, interrupted, eof bool
}

func readTransport(reader io.Reader, capacity int) (transportRead, error) {
	if capacity <= 0 {
		return transportRead{}, nil
	}
	buffer := make([]byte, min(capacity, transportReadLimit))
	count, err := reader.Read(buffer)
	if count < 0 || count > len(buffer) {
		return transportRead{}, errors.New("terminal reader exceeded supplied bytes")
	}
	read := transportRead{data: buffer[:count]}
	switch {
	case err == nil:
	case errors.Is(err, syscall.EAGAIN), errors.Is(err, syscall.EWOULDBLOCK):
		read.quiet = count == 0
	case errors.Is(err, syscall.EINTR):
		read.interrupted = true
	case errors.Is(err, io.EOF):
		read.eof = true
	default:
		return read, err
	}
	return read, nil
}

func writeTransport(writer io.Writer, queue *[]byte, capacity int) (int, error) {
	offer := (*queue)[:min(len(*queue), capacity)]
	if len(offer) == 0 {
		return 0, nil
	}
	count, err := writer.Write(offer)
	if count < 0 || count > len(offer) {
		return 0, errors.New("terminal writer exceeded supplied bytes")
	}
	*queue = (*queue)[count:]
	if errors.Is(err, io.ErrShortWrite) {
		if err == io.ErrShortWrite && count > 0 && count < len(offer) {
			return count, nil
		}
		return count, err
	}
	if errors.Is(err, syscall.EAGAIN) || errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EINTR) {
		return count, nil
	}
	if err == nil && count == 0 {
		return 0, errors.New("terminal write made no progress")
	}
	return count, err
}

func flushTransport(display TransportDisplay) (bool, error) {
	err := display.Flush()
	if errors.Is(err, syscall.EAGAIN) || errors.Is(err, syscall.EWOULDBLOCK) {
		return false, nil
	}
	return err == nil, err
}

func (t *Transport) retainOuter(read transportRead) {
	if len(read.data) > 0 {
		t.retainHuman(read.data)
	}
	if read.eof {
		t.flushReplyPrefix()
		t.outerEOF = true
	}
}

func (t *Transport) retainChild(read transportRead) {
	if len(read.data) > 0 {
		t.display = append(t.display, read.data...)
		t.pendingObservation = append(t.pendingObservation, read.data...)
	}
	if read.eof {
		t.childEOF = true
	}
}

func (t *Transport) readOuter(outer io.Reader, capacity int) (transportRead, error) {
	if t.outerEOF {
		return transportRead{}, nil
	}
	return readTransport(outer, min(capacity, t.limits.InputBytes-len(t.input)))
}

func (t *Transport) readChild(native io.Reader, capacity int) (transportRead, error) {
	if t.childEOF {
		return transportRead{}, nil
	}
	return readTransport(native, min(capacity, t.limits.DisplayBytes-len(t.display)))
}

func (t *Transport) observePending(observer TransportObserver, budget int, deadline time.Time) (int, error) {
	if !t.retryObservation && len(t.pendingObservation) == 0 {
		return 0, nil
	}
	if err := t.checkDeadline(deadline); err != nil {
		return 0, err
	}
	if t.retryObservation {
		if err := observer.Observe(t.Snapshot()); err != nil {
			return 0, err
		}
		if err := t.checkDeadline(deadline); err != nil {
			return 0, err
		}
		t.retryObservation = false
	}
	base := t.sequence
	var observeErr error
	consumed := t.model.FeedObserved(t.pendingObservation[:min(budget, len(t.pendingObservation))], func(end int, snapshot screen.Snapshot) bool {
		t.sequence = advanceTransportCounter(base, uint64(end))
		t.childSequence = t.sequence
		if observeErr = t.checkDeadline(deadline); observeErr == nil {
			observeErr = observer.Observe(TransportSnapshot{OutputSequence: t.sequence, Screen: snapshot})
		}
		if observeErr == nil {
			observeErr = t.checkDeadline(deadline)
		}
		return observeErr == nil
	})
	t.pendingObservation = t.pendingObservation[consumed:]
	t.retryObservation = observeErr != nil && len(t.pendingObservation) == 0
	return consumed, observeErr
}

func (t *Transport) markManual() {
	t.manualQueued = len(t.input) != 0
	t.manualOutput = outputBoundary{t.sequence, true}
}

func (t *Transport) recordEditorInput() {
	t.editorInputGeneration = advanceTransportCounter(t.editorInputGeneration, 1)
	t.cancelLookup()
	t.markManual()
}

func (t *Transport) flushReplyPrefix() {
	prefix := t.classifier.Flush()
	t.lastPrefixByte = time.Time{}
	if len(prefix) == 0 {
		return
	}
	t.humanGeneration = advanceTransportCounter(t.humanGeneration, uint64(len(prefix)))
	t.recordEditorInput()
	if bytes.Equal(prefix, []byte{0x1b}) && !t.manualQueued && t.escapeOutput.known {
		t.manualOutput = t.escapeOutput
	}
	t.trackManualSubmit(prefix, t.inputReceived, false)
}

func (t *Transport) expireReplyPrefix(now time.Time) {
	if t.classifier.HasPendingPrefix() && now.Sub(t.lastPrefixByte) >= replyPrefixBound {
		t.flushReplyPrefix()
	}
}

func (t *Transport) retainHuman(data []byte) {
	now := t.now()
	t.expireReplyPrefix(now)
	t.input = append(t.input, data...)
	var editorInput bool
	for _, next := range data {
		t.inputReceived = advanceTransportCounter(t.inputReceived, 1)
		update := t.classifier.Push(next)
		resolved := update.Resolved
		if resolved == nil {
			continue
		}
		count := uint64(len(resolved.Bytes))
		switch resolved.Kind {
		case terminal.InputManual, terminal.InputPaste:
			t.humanGeneration = advanceTransportCounter(t.humanGeneration, count)
			editorInput = true
		case terminal.InputPointer:
			t.pointerGeneration = advanceTransportCounter(t.pointerGeneration, count)
			editorInput = editorInput || !resolved.MotionOnly
		}
		if resolved.Kind == terminal.InputManual && update.Boundary != terminal.PasteBoundaryStart {
			t.trackManualSubmit(resolved.Bytes, t.inputReceived, true)
		} else {
			t.manualSubmitPrefix = t.manualSubmitPrefix[:0]
		}
	}
	if editorInput {
		t.recordEditorInput()
	}
	if t.classifier.HasPendingPrefix() {
		t.lastPrefixByte = now
	} else {
		t.lastPrefixByte = time.Time{}
	}
}

func (t *Transport) trackManualSubmit(data []byte, end uint64, bindToWrite bool) {
	if len(t.manualSubmitKey) == 0 {
		return
	}
	keys := [][]byte{t.manualSubmitKey}
	if bytes.Equal(t.manualSubmitKey, []byte{'\r'}) {
		keys = append(keys, []byte("\x1b[13u"), []byte("\x1b[13;1u"), []byte("\x1b[27;1;13~"))
	}
	previous := t.manualSubmitGeneration
	for _, next := range data {
		t.manualSubmitPrefix = append(t.manualSubmitPrefix, next)
		for len(t.manualSubmitPrefix) != 0 {
			matched := false
			for _, key := range keys {
				if bytes.Equal(key, t.manualSubmitPrefix) {
					t.manualSubmitGeneration = advanceTransportCounter(t.manualSubmitGeneration, 1)
					t.manualSubmitPrefix = t.manualSubmitPrefix[:0]
					matched = true
					break
				}
				matched = matched || bytes.HasPrefix(key, t.manualSubmitPrefix)
			}
			if matched {
				break
			}
			copy(t.manualSubmitPrefix, t.manualSubmitPrefix[1:])
			t.manualSubmitPrefix = t.manualSubmitPrefix[:len(t.manualSubmitPrefix)-1]
		}
	}
	if bindToWrite && t.manualSubmitGeneration != previous {
		t.pendingSubmits = append(t.pendingSubmits, pendingManualSubmit{end, t.manualSubmitGeneration})
	}
}

func (t *Transport) forwardInput(native io.Writer, budget int) (int, error) {
	var last byte
	if len(t.input) > 0 {
		last = t.input[len(t.input)-1]
	}
	count, err := writeTransport(native, &t.input, budget)
	t.inputForwarded = advanceTransportCounter(t.inputForwarded, uint64(count))
	for len(t.pendingSubmits) != 0 && t.pendingSubmits[0].end <= t.inputForwarded {
		if t.previewChat.known && t.previewChat.sequence == t.sequence && t.observationComplete() {
			t.verifiedSubmit = t.pendingSubmits[0].generation
			t.verifiedSubmitOutput = t.sequence
		}
		t.pendingSubmits = t.pendingSubmits[1:]
	}
	if count > 0 && len(t.input) == 0 {
		if t.manualQueued {
			t.markManual()
		}
		t.escapeOutput = outputBoundary{t.sequence, last == 0x1b}
	}
	return count, err
}

func (t *Transport) Tick(outer io.Reader, native io.ReadWriter, display TransportDisplay, observer TransportObserver) (TransportProgress, error) {
	t.InvalidateInputDrain()
	t.expireReplyPrefix(t.now())
	var progress TransportProgress
	for {
		read, err := t.readOuter(outer, t.limits.BytesPerTick)
		t.retainOuter(read)
		progress.HumanBytes += len(read.data)
		progress.OuterEOF = t.outerEOF
		if err != nil {
			return progress, err
		}
		if len(read.data) == 0 || read.eof || read.interrupted {
			break
		}
	}
	if t.lookup != nil {
		t.lookup.Poll(t.now())
	}
	count, err := t.forwardInput(native, len(t.input))
	progress.ForwardedBytes = count
	if err != nil {
		return progress, err
	}
	_, err = t.serviceChild(native, observer, t.limits.BytesPerTick, time.Time{})
	progress.ChildEOF = t.childEOF
	if err != nil {
		return progress, err
	}
	_, _, err = t.serviceDisplay(display, t.limits.BytesPerTick, time.Time{})
	return progress, err
}

type transportChildRound struct {
	read transportRead
	used int
}

func (t *Transport) serviceChild(native io.Reader, observer TransportObserver, budget int, deadline time.Time) (transportChildRound, error) {
	used, err := t.observePending(observer, budget, deadline)
	round := transportChildRound{used: used}
	if err != nil || used == budget {
		return round, err
	}
	read, err := t.readChild(native, budget-used)
	t.retainChild(read)
	round.read = read
	round.used += len(read.data)
	if err != nil {
		return round, err
	}
	if err := t.checkDeadline(deadline); err != nil {
		return round, err
	}
	_, err = t.observePending(observer, len(read.data), deadline)
	return round, err
}

func (t *Transport) serviceDisplay(display TransportDisplay, budget int, deadline time.Time) (int, bool, error) {
	count, err := writeTransport(display, &t.display, budget)
	if err != nil {
		return count, false, err
	}
	if err := t.checkDeadline(deadline); err != nil {
		return count, false, err
	}
	flushed, err := flushTransport(display)
	if err == nil {
		err = t.checkDeadline(deadline)
	}
	return count, flushed, err
}

func (t *Transport) QuiesceForInput(outer io.Reader, native io.ReadWriter, display TransportDisplay, observer TransportObserver, deadline time.Time) (InputDrain, error) {
	return t.quiesce(outer, native, display, observer, deadline, true)
}

func (t *Transport) QuiesceForPreviewContinuation(outer io.Reader, native io.ReadWriter, display TransportDisplay, observer TransportObserver, deadline time.Time) (InputDrain, error) {
	return t.quiesce(outer, native, display, observer, deadline, false)
}

func (t *Transport) quiesce(outer io.Reader, native io.ReadWriter, display TransportDisplay, observer TransportObserver, deadline time.Time, forward bool) (InputDrain, error) {
	t.InvalidateInputDrain()
	if deadline.IsZero() {
		return InputDrain{}, errTransportDeadline
	}
	outerBudget, forwardBudget := t.limits.BytesPerTick, t.limits.BytesPerTick
	childBudget, displayBudget := t.limits.BytesPerTick, t.limits.BytesPerTick
	for range transportRoundLimit {
		if err := t.checkDeadline(deadline); err != nil {
			return InputDrain{}, err
		}
		t.expireReplyPrefix(t.now())
		read, err := t.readOuter(outer, outerBudget)
		t.retainOuter(read)
		outerBudget -= len(read.data)
		if err != nil {
			return InputDrain{}, err
		}
		if err := t.checkDeadline(deadline); err != nil {
			return InputDrain{}, err
		}
		if forward {
			count, err := t.forwardInput(native, forwardBudget)
			forwardBudget -= count
			if err != nil {
				return InputDrain{}, err
			}
			if err := t.checkDeadline(deadline); err != nil {
				return InputDrain{}, err
			}
		}
		child, err := t.serviceChild(native, observer, childBudget, deadline)
		childBudget -= child.used
		if err != nil {
			return InputDrain{}, err
		}
		count, _, err := t.serviceDisplay(display, displayBudget, deadline)
		displayBudget -= count
		if err != nil {
			return InputDrain{}, err
		}
		switch {
		case read.interrupted || child.read.interrupted:
			return InputDrain{Blocker: "terminal input interrupted"}, nil
		case t.outerEOF:
			return InputDrain{Blocker: "outer terminal closed"}, nil
		case t.childEOF:
			return InputDrain{Blocker: "native output closed"}, nil
		case !forward && child.read.quiet && t.ManualInputPending():
			return InputDrain{Blocker: "outer input pending"}, nil
		case read.quiet && child.read.quiet && len(t.input) == 0 && len(t.display) < t.limits.DisplayBytes:
			return t.finishDrain(observer, deadline, forward)
		}
	}
	return InputDrain{Blocker: "terminal output still arriving"}, nil
}

func (t *Transport) finishDrain(observer TransportObserver, deadline time.Time, forward bool) (InputDrain, error) {
	if forward && t.classifier.HasPendingPrefix() {
		return InputDrain{Blocker: "terminal reply pending"}, nil
	}
	if t.ManualInputPending() {
		return InputDrain{Blocker: "outer input pending"}, nil
	}
	if !t.observationComplete() {
		return InputDrain{Blocker: "observation incomplete"}, nil
	}
	health := observer.InputHealth()
	acquiredAt := t.now()
	if !acquiredAt.Before(deadline) {
		return InputDrain{}, errTransportDeadline
	}
	if blocker := observationBlocker(health); blocker != "" {
		return InputDrain{Blocker: blocker}, nil
	}
	proof := DrainedInput{
		HumanGeneration: t.humanGeneration, PointerGeneration: t.pointerGeneration, OutputSequence: t.sequence,
		owner: t, turn: t.turn, childSequence: t.childSequence, resizeGeneration: t.resizeGeneration,
		acquiredAt: acquiredAt, health: health,
	}
	t.latestInputProof = new(proof)
	return InputDrain{Proof: &proof}, nil
}

func (t *Transport) DrainExitedChild(native io.Reader, display TransportDisplay) (bool, error) {
	t.InvalidateInputDrain()
	read, err := t.readChild(native, t.limits.BytesPerTick)
	t.display = append(t.display, read.data...)
	t.childEOF = t.childEOF || read.eof
	if err != nil {
		return false, err
	}
	_, flushed, err := t.serviceDisplay(display, t.limits.BytesPerTick, time.Time{})
	return t.childEOF && len(t.display) == 0 && flushed, err
}

func (t *Transport) PollPreviewOuter(outer io.Reader, deadline time.Time) (string, error) {
	if err := t.checkDeadline(deadline); err != nil {
		return "", err
	}
	generation := t.humanGeneration
	t.expireReplyPrefix(t.now())
	read, err := t.readOuter(outer, t.limits.BytesPerTick)
	t.retainOuter(read)
	if generation != t.humanGeneration {
		read.quiet = false
	}
	return t.previewPollResult(read, err, deadline)
}

func (t *Transport) PollPreviewChild(native io.Reader, deadline time.Time) (string, error) {
	if err := t.checkDeadline(deadline); err != nil {
		return "", err
	}
	read, err := t.readChild(native, t.limits.BytesPerTick)
	t.retainChild(read)
	return t.previewPollResult(read, err, deadline)
}

func (t *Transport) previewPollResult(read transportRead, readErr error, deadline time.Time) (string, error) {
	if !read.quiet || readErr != nil {
		t.InvalidateInputDrain()
	}
	if readErr != nil {
		return "", readErr
	}
	if err := t.checkDeadline(deadline); err != nil {
		return "", err
	}
	switch {
	case read.interrupted:
		return "interrupted", nil
	case read.quiet:
		return "quiet", nil
	default:
		return "changed", nil
	}
}
