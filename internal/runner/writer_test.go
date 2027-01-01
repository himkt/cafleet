package runner

import (
	"errors"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/control"
)

func TestNativeWriterRejectsForeignStaleAndExpiredDrainProofs(t *testing.T) {
	for _, tc := range []struct {
		name   string
		change func(*testing.T, *transportTestFixture) *transportTestFixture
	}{
		{"foreign transport", func(t *testing.T, _ *transportTestFixture) *transportTestFixture {
			return transportTestNew(t, transportTestLimits())
		}},
		{"later transport turn", func(t *testing.T, f *transportTestFixture) *transportTestFixture {
			f.tick(t)
			return f
		}},
		{"deadline reached", func(_ *testing.T, f *transportTestFixture) *transportTestFixture {
			f.now = f.until
			return f
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			original := transportTestNew(t, transportTestLimits())
			proof := transportTestProof(t, original)
			f := tc.change(t, original)
			writer := NewNativeWriter(f.transport)
			_, err := writer.PreviewReady(proof, &f.outer, &f.native, f.until)
			writerTestRefused(t, err)
			_, err = writer.WritePreview(proof, writerTestNoIO(t), []byte("preview"), f.until)
			writerTestRefused(t, err)
		})
	}
}

func TestNativeWriterRequiresComposerEvidenceAndHealthyObservationPersistence(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	writer := NewNativeWriter(f.transport)
	observer := &writerTestObserver{
		health: control.ObservationHealth{Visibility: "visible", Eligibility: "hold:interaction"},
	}
	result, err := f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, observer, f.until)
	if err != nil || result.Proof == nil {
		t.Fatalf("healthy visible interaction should yield observation proof: %+v, %v", result, err)
	}
	writerTestRefused(t, writer.ValidateComposer(result.Proof, f.until))
	if err := writer.ValidatePermission(result.Proof, f.until); err != nil {
		t.Fatalf("healthy interaction proof failed permission validation: %v", err)
	}
	observer.health = control.ObservationHealth{Visibility: "not_visible", Eligibility: "composer_empty"}
	if proof := transportTestProof(t, f); writer.ValidateComposer(proof, f.until) != nil {
		t.Fatal("fresh, healthy empty-composer proof was rejected")
	}
	f.outer.queue("x")
	writerTestRefused(t, writer.ValidateComposer(transportTestProof(t, f), f.until))
	f.native.input.queue("\r\x1b[K")
	if err := writer.ValidateComposer(transportTestProof(t, f), f.until); err != nil {
		t.Fatalf("empty composer after native redraw: %v", err)
	}

	observer.health = control.ObservationHealth{Visibility: "not_visible", Eligibility: "hold:gap", PendingCount: 1}
	result, err = f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, observer, f.until)
	transportTestPending(t, result, err, "observation transitions pending")
	diagnostic := "storage_pressure"
	observer.health.Degraded, observer.health.Diagnostic = true, &diagnostic
	result, err = f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, observer, f.until)
	transportTestPending(t, result, err, "observation degraded: storage_pressure")
}

func TestNativeWriterPreviewRepollsOuterBeforeChildAndRetainsLateBytes(t *testing.T) {
	for _, tc := range []struct {
		name             string
		key, child       string
		interrupt        bool
		wantReady        PreviewReadiness
		wantChildAtCheck string
	}{
		{name: "late outer wins over redraw", key: "key", child: "redraw", wantReady: "changed"},
		{name: "late child is prefetched", child: "redraw", wantReady: "changed", wantChildAtCheck: "redraw"},
		{name: "interrupted outer revokes proof", child: "redraw", interrupt: true, wantReady: "interrupted"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			writer := NewNativeWriter(f.transport)
			proof := transportTestProof(t, f)
			f.native.input.queue(tc.child)
			f.outer.interrupt = tc.interrupt
			if tc.key != "" {
				f.outer.queue(tc.key)
			}
			got, err := writer.PreviewReady(proof, &f.outer, &f.native, f.until)
			if err != nil || got != tc.wantReady || f.outer.consumed != tc.key ||
				f.native.input.consumed != tc.wantChildAtCheck || f.transport.Snapshot().OutputSequence != 0 {
				t.Fatalf("readiness=%q, error=%v, outer=%q, child=%q, screen sequence=%d",
					got, err, f.outer.consumed, f.native.input.consumed, f.transport.Snapshot().OutputSequence)
			}
			_, err = writer.WritePreview(proof, writerTestNoIO(t), []byte("preview"), f.until)
			writerTestRefused(t, err)

			resumed := transportTestProof(t, f)
			if f.native.output.bytes != tc.key || f.display.bytes != tc.child ||
				f.transport.Snapshot().Screen.Contents != tc.child || resumed.OutputSequence != uint64(len(tc.child)) {
				t.Fatalf("next proof=%+v; native=%q, display=%q, screen=%q",
					resumed, f.native.output.bytes, f.display.bytes, f.transport.Snapshot().Screen.Contents)
			}
		})
	}
}

func TestNativeWriterPreviewConsumesAuthorityForEveryAttempt(t *testing.T) {
	for _, tc := range []struct {
		name, want string
		n          int
		writeErr   error
	}{
		{"full write", "complete", 3, nil},
		{"short write", "partial", 1, nil},
		{"zero preview progress", "pending", 0, nil},
		{"would block", "pending", 0, syscall.EAGAIN},
		{"interrupted write", "pending", 0, syscall.EINTR},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			writer := NewNativeWriter(f.transport)
			proof := transportTestProof(t, f)
			const literal = "界"
			_, err := writer.WritePreview(proof, writerTestNoIO(t), []byte(literal), f.until)
			writerTestRefused(t, err)
			writerTestReady(t, writer, f, proof)
			var accepted string
			var offers []string
			native := writerTestSink(func(p []byte) (int, error) {
				offers = append(offers, string(p))
				if string(p) != literal {
					t.Fatalf("unexpected preview offer %q", p)
				}
				writerTestRefused(t, f.transport.ValidateInputProof(proof, f.until))
				accepted += string(p[:tc.n])
				return tc.n, tc.writeErr
			})
			got, err := writer.WritePreview(proof, native, []byte(literal), f.until)
			if err != nil || got.State != tc.want || got.Bytes != tc.n || !slices.Equal(offers, []string{literal}) ||
				accepted != literal[:tc.n] {
				t.Fatalf("write = %+v, %v; offers %q, accepted bytes %q", got, err, offers, accepted)
			}
			_, err = writer.WritePreview(proof, writerTestNoIO(t), []byte(literal[tc.n:]), f.until)
			writerTestRefused(t, err)
			if tc.n < len(literal) {
				fresh := transportTestProof(t, f)
				writerTestReady(t, writer, f, fresh)
				got, err = writer.WritePreview(fresh, &f.native, []byte(literal[tc.n:]), f.until)
				if err != nil || got.State != "complete" || accepted+f.native.output.bytes != literal {
					t.Fatalf("fresh suffix write = %+v, %v; combined accepted bytes = %q", got, err, accepted+f.native.output.bytes)
				}
			}
		})
	}
}

func TestNativeWriterProgrammaticProofAndDeadlineAreCheckedBeforeIO(t *testing.T) {
	for _, tc := range []struct {
		name      string
		reject    bool
		wantProof bool
	}{
		{"reservation refused", true, true},
		{"write cutoff reached after reservation check", false, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			writer := NewNativeWriter(f.transport)
			proof := transportTestProof(t, f)
			cutoff := f.now.Add(50 * time.Millisecond)
			guard := &writerTestGuard{begin: func(transport *Transport, bytes []byte, deadline time.Time) (time.Time, error) {
				if !deadline.Equal(f.until) || string(bytes) != "reserved" {
					t.Fatalf("guard received bytes %q and deadline %v", bytes, deadline)
				}
				if err := transport.ValidateInputProof(proof, cutoff); err != nil {
					t.Fatal(err)
				}
				if tc.reject {
					return time.Time{}, errors.New("reservation owner changed")
				}
				f.now = cutoff
				return cutoff, nil
			}}
			_, err := writer.WriteProgrammatic(writerTestNoIO(t), []byte("reserved"), guard, f.until)
			writerTestRefused(t, err)
			if (f.transport.ValidateInputProof(proof, f.until) == nil) != tc.wantProof ||
				!slices.Equal(guard.steps, []string{"begin"}) {
				t.Fatalf("failed admission guard phases = %q; want only pre-I/O validation", guard.steps)
			}
		})
	}
}

func TestNativeWriterRecordsAcceptedBytesBeforeCompletionDeadline(t *testing.T) {
	for _, deferred := range []bool{false, true} {
		name := "immediate write"
		if deferred {
			name = "deferred write"
		}
		t.Run(name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			writer := NewNativeWriter(f.transport)
			f.outer.queue("manual")
			proof := transportTestProof(t, f)
			guard := &writerTestGuard{
				deferred: deferred,
				begin: func(transport *Transport, bytes []byte, deadline time.Time) (time.Time, error) {
					if string(bytes) != "literal" || !deadline.Equal(f.until) {
						t.Fatalf("guard received %q and deadline %v", bytes, deadline)
					}
					return f.until, transport.ValidateInputProof(proof, deadline)
				},
			}
			native := writerTestSink(func(p []byte) (int, error) {
				guard.steps = append(guard.steps, "write")
				writerTestRefused(t, f.transport.ValidateInputProof(proof, f.until))
				if _, err := f.native.Write(p[:2]); err != nil {
					t.Fatal(err)
				}
				f.now = f.until
				return 2, nil
			})
			got, err := writer.WriteProgrammatic(native, []byte("literal"), guard, f.until)
			if deferred {
				if err != nil || got.State != "partial" || got.Bytes != 2 {
					t.Fatalf("deferred write = %+v, %v; want accounted two-byte prefix", got, err)
				}
			} else if err == nil || !strings.Contains(err.Error(), "deadline") {
				t.Fatalf("immediate write = %+v, %v; want expired completion", got, err)
			}
			if f.native.output.bytes != "manualli" || !slices.Equal(guard.steps, []string{"begin", "possible", "write", "record"}) ||
				guard.written != 2 || guard.offered != len("literal") || guard.writeErr != nil {
				t.Fatalf("native bytes=%q, guard phases=%q, accounted=%d/%d, write error=%v",
					f.native.output.bytes, guard.steps, guard.written, guard.offered, guard.writeErr)
			}
		})
	}
}

func TestNativeWriterKeepsIOErrorPrimaryWhenRecordingAlsoFails(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	writer := NewNativeWriter(f.transport)
	proof := transportTestProof(t, f)
	primary := errors.New("native writer disconnected")
	guard := &writerTestGuard{
		begin: func(transport *Transport, _ []byte, deadline time.Time) (time.Time, error) {
			return deadline, transport.ValidateInputProof(proof, deadline)
		},
		recordErr: errors.New("input accounting failed"),
	}
	_, err := writer.WriteProgrammatic(writerTestSink(func([]byte) (int, error) {
		guard.steps = append(guard.steps, "write")
		return 0, primary
	}), []byte("literal"), guard, f.until)
	if err == nil || !strings.HasPrefix(err.Error(), primary.Error()) || !strings.Contains(err.Error(), guard.recordErr.Error()) ||
		!errors.Is(guard.writeErr, primary) || !slices.Equal(guard.steps, []string{"begin", "possible", "write", "record"}) {
		t.Fatalf("write error=%v, recorded error=%v, phases=%q; want both errors in order", err, guard.writeErr, guard.steps)
	}
}

type writerTestObserver struct {
	transportTestObserver
	health control.ObservationHealth
}

func (o *writerTestObserver) InputHealth() control.ObservationHealth { return o.health }

type writerTestSink func([]byte) (int, error)

func (sink writerTestSink) Write(p []byte) (int, error) { return sink(p) }

func writerTestNoIO(t *testing.T) writerTestSink {
	t.Helper()
	return func(data []byte) (int, error) {
		t.Fatalf("refused attempt touched native writer with %q", data)
		return 0, errors.New("unexpected native write")
	}
}

func writerTestReady(t *testing.T, writer *NativeWriter, f *transportTestFixture, proof *DrainedInput) {
	t.Helper()
	got, err := writer.PreviewReady(proof, &f.outer, &f.native, f.until)
	if err != nil || got != "ready" {
		t.Fatalf("fresh preview readiness = %q, %v; want ready", got, err)
	}
}

func writerTestRefused(t *testing.T, err error) {
	t.Helper()
	if err == nil {
		t.Fatal("stale or inadmissible native action was accepted")
	}
}

type writerTestGuard struct {
	begin            func(*Transport, []byte, time.Time) (time.Time, error)
	steps            []string
	deferred         bool
	written, offered int
	writeErr         error
	recordErr        error
}

func (g *writerTestGuard) BeginWrite(t *Transport, p []byte, deadline time.Time) (time.Time, error) {
	g.steps = append(g.steps, "begin")
	return g.begin(t, p, deadline)
}

func (g *writerTestGuard) MarkIOPossible() { g.steps = append(g.steps, "possible") }

func (g *writerTestGuard) RecordWriteResult(written int, writeErr error, offered int) error {
	g.steps = append(g.steps, "record")
	g.written, g.writeErr, g.offered = written, writeErr, offered
	return g.recordErr
}

func (*writerTestGuard) WritesComposerLiteral() bool { return true }
func (g *writerTestGuard) Deferred() bool            { return g.deferred }
