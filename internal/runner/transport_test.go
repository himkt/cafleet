package runner

import (
	"errors"
	"io"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/screen"
)

func TestTransportContinuationObservesRedrawBeforeForwardingPendingInput(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	f.outer.queue("man", "ual", "\r")
	f.native.input.queue("re", "dr", "aw")

	result, err := f.transport.QuiesceForPreviewContinuation(&f.outer, &f.native, &f.display, &f.observer, f.until)
	transportTestPending(t, result, err, "outer input pending")
	if f.native.output.bytes != "" || len(f.native.output.offers) != 0 || f.transport.PendingInputBytes() != len("manual\r") ||
		!f.transport.ManualInputPending() {
		t.Fatalf("preview continuation forwarded or discarded input: offers=%q, pending=%d",
			f.native.output.offers, f.transport.PendingInputBytes())
	}
	if got := f.transport.Snapshot(); got.OutputSequence != 6 || got.Screen.Contents != "redraw" || f.display.bytes != "redraw" {
		t.Fatalf("pending-input redraw = sequence %d contents %q display %q",
			got.OutputSequence, got.Screen.Contents, f.display.bytes)
	}
	proof := transportTestProof(t, f)
	if f.native.output.bytes != "manual\r" || proof.HumanGeneration != 7 || proof.OutputSequence != 6 {
		t.Fatalf("resumed input = %q, proof %+v; want exactly one manual line and redraw binding", f.native.output.bytes, proof)
	}
}

func TestTransportDrainNeedsAQuietRoundWithinBudgets(t *testing.T) {
	for _, tc := range []struct {
		name         string
		width, limit int
	}{
		{"round limit", 1, 8},
		{"byte limit", 32, 32},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			f.outer.queueChunks(strings.Repeat("h", tc.limit+1), tc.width)
			f.native.input.queueChunks(strings.Repeat("c", tc.limit+1), tc.width)
			result, err := f.drain()
			transportTestPending(t, result, err, "terminal output still arriving")
			if f.outer.consumed != strings.Repeat("h", tc.limit) || f.native.input.consumed != strings.Repeat("c", tc.limit) ||
				f.native.output.bytes != f.outer.consumed || f.display.bytes != f.native.input.consumed {
				t.Fatalf("bounded round consumed outer=%q child=%q and wrote native=%q display=%q",
					f.outer.consumed, f.native.input.consumed, f.native.output.bytes, f.display.bytes)
			}
			proof := transportTestProof(t, f)
			if proof.OutputSequence != uint64(tc.limit+1) || proof.HumanGeneration != uint64(tc.limit+1) ||
				f.native.output.bytes != strings.Repeat("h", tc.limit+1) || f.display.bytes != strings.Repeat("c", tc.limit+1) {
				t.Fatalf("next drain proof = %+v, native bytes = %q, display bytes = %q",
					proof, f.native.output.bytes, f.display.bytes)
			}
		})
	}
}

func TestTransportFullQueuesKeepUTF8AndPartialWritesOrdered(t *testing.T) {
	f := transportTestNew(t, TransportLimits{InputBytes: 4, DisplayBytes: 4, BytesPerTick: 32})
	const keys, output = "a界b", "界ab"
	f.outer.queueChunks(keys, 2)
	f.native.input.queueChunks(output, 2)
	f.native.output.blocked, f.display.blocked = true, true
	result, err := f.drain()
	transportTestPending(t, result, err, "")
	if f.outer.consumed != keys[:4] || f.native.input.consumed != output[:4] ||
		f.transport.PendingInputBytes() != 4 || f.transport.PendingDisplayBytes() != 4 {
		t.Fatalf("full queues read input %q, output %q; pending %d input, %d display",
			f.outer.consumed, f.native.input.consumed, f.transport.PendingInputBytes(), f.transport.PendingDisplayBytes())
	}
	f.native.output.blocked, f.native.output.maxWrite = false, 1
	result, err = f.drain()
	transportTestPending(t, result, err, "")
	if f.native.output.bytes != keys || f.native.input.consumed != output[:4] {
		t.Fatalf("native input and blocked display interfered: native=%q child consumed=%q", f.native.output.bytes, f.native.input.consumed)
	}
	f.display.blocked, f.display.maxWrite = false, 1
	proof := transportTestProof(t, f)
	for range len(output) {
		if f.transport.PendingDisplayBytes() == 0 {
			break
		}
		f.tick(t)
	}
	if f.display.bytes != output || f.transport.Snapshot().Screen.Contents != output || proof.OutputSequence != uint64(len(output)) {
		t.Fatalf("resumed display = %q, screen = %q, proof = %+v",
			f.display.bytes, f.transport.Snapshot().Screen.Contents, proof)
	}
}

func TestTransportTickOffersMixedReplyBurstTogetherAndServicesChildAfterPartialWrite(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	const burst = "x\x1b[24;80R\x1b[M\xff\x80\x7fy"
	const redraw = "redraw"
	f.outer.queueChunks(burst, 3)
	f.native.input.queue(redraw)
	f.native.output.maxWrite, f.native.output.writeErr = 3, io.ErrShortWrite
	f.display.maxWrite, f.display.writeErr = 2, io.ErrShortWrite

	progress := f.tick(t)
	if !slices.Equal(f.native.output.offers, []string{burst}) || progress.HumanBytes != len(burst) ||
		progress.ForwardedBytes != 3 || f.native.output.bytes != burst[:3] ||
		!slices.Equal(f.display.offers, []string{redraw}) || f.display.bytes != redraw[:2] ||
		f.transport.PendingInputBytes() != len(burst[3:]) || f.transport.PendingDisplayBytes() != len(redraw[2:]) {
		t.Fatalf("mixed turn = %+v, child offers=%q, child bytes=%q, display offers=%q, display bytes=%q",
			progress, f.native.output.offers, f.native.output.bytes, f.display.offers, f.display.bytes)
	}
	f.outer.queue("z")
	f.native.input.queue("!")
	f.native.output.maxWrite, f.native.output.writeErr = 0, nil
	f.display.maxWrite, f.display.writeErr = 0, nil
	f.tick(t)
	if !slices.Equal(f.native.output.offers, []string{burst, burst[3:] + "z"}) ||
		f.native.output.bytes != burst+"z" || !slices.Equal(f.display.offers, []string{redraw, redraw[2:] + "!"}) ||
		f.display.bytes != redraw+"!" || f.transport.PendingInputBytes() != 0 || f.transport.PendingDisplayBytes() != 0 {
		t.Fatalf("retained suffixes: child offers=%q, child bytes=%q, display offers=%q, display bytes=%q",
			f.native.output.offers, f.native.output.bytes, f.display.offers, f.display.bytes)
	}
	proof := transportTestProof(t, f)
	if proof.HumanGeneration != 3 || proof.PointerGeneration != 6 {
		t.Fatalf("mixed classification = %+v; want 3 manual and 6 pointer bytes", proof)
	}
}

func TestTransportTickPropagatesWriteFailures(t *testing.T) {
	for _, endpoint := range []string{"child input", "outer display"} {
		for _, tc := range []struct {
			name     string
			accepted int
			writeErr error
		}{
			{"short write without progress", 0, io.ErrShortWrite},
			{"unrelated error after progress", 2, io.ErrClosedPipe},
			{"short write joined with retryable and unrelated errors", 2, errors.Join(io.ErrShortWrite, syscall.EAGAIN, io.ErrClosedPipe)},
		} {
			t.Run(endpoint+"/"+tc.name, func(t *testing.T) {
				f := transportTestNew(t, transportTestLimits())
				const offered = "abcdef"
				writer, pending := &f.native.output, f.transport.PendingInputBytes
				if endpoint == "child input" {
					f.outer.queue(offered)
				} else {
					f.native.input.queue(offered)
					writer, pending = &f.display, f.transport.PendingDisplayBytes
				}
				writer.maxWrite, writer.zeroWrite, writer.writeErr = tc.accepted, tc.accepted == 0, tc.writeErr
				_, err := f.transport.Tick(&f.outer, &f.native, &f.display, &f.observer)
				if !errors.Is(err, tc.writeErr) || writer.bytes != offered[:tc.accepted] ||
					!slices.Equal(writer.offers, []string{offered}) || pending() != len(offered[tc.accepted:]) {
					t.Fatalf("failed write: error=%v, offers=%q, accepted=%q, pending=%d; want %v, prefix=%q, suffix=%q",
						err, writer.offers, writer.bytes, pending(), tc.writeErr, offered[:tc.accepted], offered[tc.accepted:])
				}
			})
		}
	}
}

func TestTransportSplitReplyUsesTimeOfReadCompletionForPrefixExpiry(t *testing.T) {
	for _, tc := range []struct {
		name  string
		delay time.Duration
		human uint64
	}{
		{"before cutoff", 99 * time.Millisecond, 0},
		{"at cutoff", 100 * time.Millisecond, 3},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			f.outer.queue("\x1b[")
			result, err := f.drain()
			transportTestPending(t, result, err, "terminal reply pending")
			if got := f.native.output.bytes; got != "\x1b[" || !f.transport.ManualInputPending() {
				t.Fatalf("pending reply forwarded=%q, pending=%t", got, f.transport.ManualInputPending())
			}
			f.outer.queue("I")
			f.outer.afterRead = func() { f.now = f.now.Add(tc.delay) }
			f.tick(t)
			proof := transportTestProof(t, f)
			if f.native.output.bytes != "\x1b[I" || proof.HumanGeneration != tc.human || f.transport.ManualInputPending() {
				t.Fatalf("reply forwarded=%q, proof=%+v, pending=%t",
					f.native.output.bytes, proof, f.transport.ManualInputPending())
			}
		})
	}
}

func TestTransportDeadlinePreservesCompletedReadsAndPreventsLaterIO(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	f.outer.queue("key")
	f.native.input.queue("old", "new")
	f.outer.afterRead = func() { f.now = f.until }
	result, err := f.drain()
	transportTestDeadline(t, result, err)
	if f.transport.PendingInputBytes() != 3 || f.native.output.bytes != "" || f.native.input.consumed != "" {
		t.Fatalf("outer deadline lost input or did later IO: pending=%d, forwarded=%q, child=%q",
			f.transport.PendingInputBytes(), f.native.output.bytes, f.native.input.consumed)
	}

	f.until = f.now.Add(time.Second)
	f.native.input.afterRead = func() { f.now = f.until }
	result, err = f.drain()
	transportTestDeadline(t, result, err)
	if f.native.output.bytes != "key" || f.native.input.consumed != "old" || len(f.observer.frames) != 0 || f.display.bytes != "" {
		t.Fatalf("child deadline failed to preserve read boundary: input=%q, read=%q, observations=%v, display=%q",
			f.native.output.bytes, f.native.input.consumed, f.observer.contents(), f.display.bytes)
	}

	f.until = f.now.Add(time.Second)
	proof := transportTestProof(t, f)
	if proof.OutputSequence != 6 || !slices.Equal(f.observer.contents(), []string{"old", "oldnew"}) || f.display.bytes != "oldnew" {
		t.Fatalf("resumed observation = %v, display=%q, proof=%+v", f.observer.contents(), f.display.bytes, proof)
	}
}

func TestTransportFailedObservationResumesBeforeReadingMoreChildOutput(t *testing.T) {
	for _, tc := range []struct{ name, output, resumed string }{
		{"unobserved suffix", "a\rb", "b"},
		{"completed snapshot", "a", "a"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			f.native.input.queue(tc.output)
			f.observer.err = errors.New("fixture observation unavailable")
			result, err := f.drain()
			if err == nil || result.Proof != nil || f.display.bytes != "" {
				t.Fatalf("failed observation = %+v, %v; display=%q", result, err, f.display.bytes)
			}
			f.observer.err, f.observer.frames = nil, nil
			f.native.input.queue("!")
			f.tick(t)
			contents := f.observer.contents()
			if len(contents) < 2 || !slices.Equal(contents[len(contents)-2:], []string{tc.resumed, tc.resumed + "!"}) ||
				f.display.bytes != tc.output+"!" || transportTestProof(t, f).OutputSequence != uint64(len(tc.output)+1) {
				t.Fatalf("observations after failure = %v, display=%q", contents, f.display.bytes)
			}
		})
	}
}

func TestTransportExitedChildFlushesFinalOutputWithoutForwardingPendingNativeInput(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	f.outer.queue("late keys")
	result, err := f.transport.QuiesceForPreviewContinuation(&f.outer, &f.native, &f.display, &f.observer, f.until)
	transportTestPending(t, result, err, "outer input pending")

	f.native.input.queue("final output")
	f.native.input.eof, f.display.blocked = true, true
	for range 2 {
		done, err := f.transport.DrainExitedChild(&f.native, &f.display)
		if err != nil || done {
			t.Fatalf("exited drain with stalled display = %t, %v; want pending", done, err)
		}
	}
	f.display.blocked = false
	done, err := f.transport.DrainExitedChild(&f.native, &f.display)
	if err != nil || !done || f.display.bytes != "final output" || f.native.output.bytes != "" ||
		f.transport.PendingInputBytes() != len("late keys") {
		t.Fatalf("exited drain = %t, %v; display=%q, forwarded=%q, pending native input=%d",
			done, err, f.display.bytes, f.native.output.bytes, f.transport.PendingInputBytes())
	}
}

func TestTransportInterruptedReadIsNotAQuietRound(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	f.outer.interrupt = true
	result, err := f.drain()
	transportTestPending(t, result, err, "terminal input interrupted")
	transportTestProof(t, f)
}

type transportTestFixture struct {
	transport  *Transport
	now, until time.Time
	outer      transportTestReader
	native     transportTestNative
	display    transportTestWriter
	observer   transportTestObserver
}

func transportTestLimits() TransportLimits {
	return TransportLimits{InputBytes: 64, DisplayBytes: 64, BytesPerTick: 32}
}

func transportTestNew(t *testing.T, limits TransportLimits) *transportTestFixture {
	t.Helper()
	now := time.Unix(100, 0)
	f := &transportTestFixture{now: now, until: now.Add(time.Second)}
	model, err := screen.New(6, 80, nil)
	if err != nil {
		t.Fatal(err)
	}
	f.transport, err = NewTransport(model, limits, func() time.Time { return f.now })
	if err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *transportTestFixture) drain() (InputDrain, error) {
	return f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, &f.observer, f.until)
}

func (f *transportTestFixture) tick(t *testing.T) TransportProgress {
	t.Helper()
	progress, err := f.transport.Tick(&f.outer, &f.native, &f.display, &f.observer)
	if err != nil {
		t.Fatal(err)
	}
	return progress
}

func transportTestPending(t *testing.T, got InputDrain, err error, blocker string) {
	t.Helper()
	if err != nil || got.Proof != nil || got.Blocker == "" || (blocker != "" && got.Blocker != blocker) {
		t.Fatalf("pending drain = %+v, %v; want blocker %q and no proof", got, err, blocker)
	}
}

func transportTestDeadline(t *testing.T, got InputDrain, err error) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), "deadline") || got.Proof != nil {
		t.Fatalf("expired drain = %+v, %v; want deadline error and no proof", got, err)
	}
}

func transportTestProof(t *testing.T, f *transportTestFixture) *DrainedInput {
	t.Helper()
	got, err := f.drain()
	if err != nil || got.Proof == nil || got.Blocker != "" {
		t.Fatalf("quiet drain = %+v, %v; want a proof", got, err)
	}
	return got.Proof
}

type transportTestReader struct {
	chunks    []string
	consumed  string
	eof       bool
	interrupt bool
	afterRead func()
}

func (r *transportTestReader) queue(chunks ...string) { r.chunks = append(r.chunks, chunks...) }

func (r *transportTestReader) queueChunks(data string, width int) {
	for len(data) > 0 {
		count := min(len(data), width)
		r.queue(data[:count])
		data = data[count:]
	}
}

func (r *transportTestReader) Read(p []byte) (int, error) {
	if len(p) == 0 {
		panic("transport attempted a zero-capacity read")
	}
	if r.interrupt {
		r.interrupt = false
		return 0, syscall.EINTR
	}
	if len(r.chunks) == 0 {
		if r.eof {
			return 0, io.EOF
		}
		return 0, syscall.EAGAIN
	}
	n := copy(p, r.chunks[0])
	r.chunks[0] = r.chunks[0][n:]
	if r.chunks[0] == "" {
		r.chunks = r.chunks[1:]
	}
	r.consumed += string(p[:n])
	if after := r.afterRead; after != nil {
		r.afterRead = nil
		after()
	}
	return n, nil
}

type transportTestNative struct {
	input  transportTestReader
	output transportTestWriter
}

func (n *transportTestNative) Read(p []byte) (int, error)  { return n.input.Read(p) }
func (n *transportTestNative) Write(p []byte) (int, error) { return n.output.Write(p) }

type transportTestWriter struct {
	bytes     string
	offers    []string
	blocked   bool
	maxWrite  int
	zeroWrite bool
	writeErr  error
}

func (w *transportTestWriter) Write(p []byte) (int, error) {
	if len(p) == 0 {
		panic("transport attempted an empty write")
	}
	if w.blocked {
		return 0, syscall.EAGAIN
	}
	w.offers = append(w.offers, string(p))
	if w.zeroWrite {
		return 0, w.writeErr
	}
	n := len(p)
	if w.maxWrite > 0 {
		n = min(n, w.maxWrite)
	}
	w.bytes += string(p[:n])
	return n, w.writeErr
}

func (w *transportTestWriter) Flush() error {
	if w.blocked {
		return syscall.EAGAIN
	}
	return nil
}

type transportTestObserver struct {
	frames []TransportSnapshot
	err    error
}

func (o *transportTestObserver) Observe(snapshot TransportSnapshot) error {
	o.frames = append(o.frames, snapshot)
	return o.err
}

func (*transportTestObserver) InputHealth() control.ObservationHealth {
	return control.ObservationHealth{Visibility: "not_visible", Eligibility: "composer_empty"}
}

func (o *transportTestObserver) contents() []string {
	contents := make([]string, 0, len(o.frames))
	for _, frame := range o.frames {
		contents = append(contents, frame.Screen.Contents)
	}
	return contents
}
