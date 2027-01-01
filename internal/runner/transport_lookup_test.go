package runner

import (
	"errors"
	"slices"
	"syscall"
	"testing"
	"time"
)

func TestTransportLookupCancelsEditorInputBeforePollingAndForwarding(t *testing.T) {
	for _, tc := range []struct {
		name, data string
		cancels    bool
	}{
		{"manual key", "x", true},
		{"bracketed paste", "\x1b[200~literal\x1b[201~", true},
		{"pointer button", "\x1b[<0;12;3M", true},
		{"terminal reply", "\x1b[24;80R", false},
		{"buttonless pointer motion", "\x1b[<35;12;3M", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			var order []string
			probe := &transportLookupProbe{order: &order, active: true}
			f.transport.SetLookup(probe)
			f.outer.queueChunks(tc.data, 3)
			f.outer.afterRead = func() { order = append(order, "read outer") }
			native := &transportLookupNative{transportTestNative: &f.native, onWrite: func() { order = append(order, "forward") }}
			if _, err := f.transport.Tick(&f.outer, native, &f.display, &f.observer); err != nil {
				t.Fatal(err)
			}
			if f.native.output.bytes != tc.data || len(probe.polls) != 1 || !probe.polls[0].Equal(f.now) || probe.active == tc.cancels {
				t.Fatalf("turn forwarded %q, polled at %v, active=%t, callbacks=%q", f.native.output.bytes, probe.polls, probe.active, order)
			}
			if tc.cancels {
				if len(order) < 4 || order[0] != "read outer" || !slices.Equal(order[len(order)-2:], []string{"poll", "forward"}) {
					t.Fatalf("lookup cancellation must run after outer input and before poll and native offer: %q", order)
				}
				for _, call := range order[1 : len(order)-2] {
					if call != "cancel" {
						t.Fatalf("unexpected lookup callback order %q", order)
					}
				}
			} else if !slices.Equal(order, []string{"read outer", "poll", "forward"}) {
				t.Fatalf("noneditor input unexpectedly canceled lookup: %q", order)
			}
		})
	}
}

func TestNativeWriterLookupDoesNotCancelBeforeAdmission(t *testing.T) {
	for _, tc := range []struct {
		name   string
		refuse bool
	}{
		{"guard refuses", true},
		{"guard returns an elapsed write deadline", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			guard := &transportLookupGuard{literal: true}
			probe := &transportLookupProbe{order: &guard.steps, active: true}
			f.transport.SetLookup(probe)
			writer := NewNativeWriter(f.transport)
			proof := transportTestProof(t, f)
			guard.begin = func(transport *Transport, _ []byte, deadline time.Time) (time.Time, error) {
				if err := transport.ValidateInputProof(proof, deadline); err != nil {
					t.Fatal(err)
				}
				if tc.refuse {
					return time.Time{}, errors.New("fixture guard refused")
				}
				return f.now, nil
			}
			_, err := writer.WriteProgrammatic(writerTestNoIO(t), []byte("literal"), guard, f.until)
			if err == nil || !probe.active || !slices.Equal(guard.steps, []string{"begin"}) {
				t.Fatalf("unadmitted write returned %v, active=%t, callbacks=%q", err, probe.active, guard.steps)
			}
			if f.transport.ComposerLiteralBlocksPreview(nil, false, f.until) {
				t.Fatal("unadmitted write established a literal boundary")
			}
		})
	}
}

func TestNativeWriterCancelsLookupBeforePossibleWriteAndGatesLiteralBeforeAccounting(t *testing.T) {
	const offer = "literal"
	ioFailure, accountingFailure := errors.New("fixture native fault"), errors.New("fixture accounting fault")
	for _, tc := range []struct {
		name                      string
		written                   int
		writeErr, recordErr       error
		literal, expired, blocked bool
	}{
		{name: "complete literal", written: len(offer), literal: true, blocked: true},
		{name: "partial with completion cutoff", written: 2, literal: true, expired: true, blocked: true},
		{name: "positive count with retryable errno", written: 2, writeErr: syscall.EAGAIN, literal: true, blocked: true},
		{name: "uncertain zero-byte fault with failed accounting", writeErr: ioFailure, recordErr: accountingFailure, literal: true, blocked: true},
		{name: "zero bytes", literal: true},
		{name: "would block", writeErr: syscall.EWOULDBLOCK, literal: true},
		{name: "interrupted", writeErr: syscall.EINTR, literal: true},
		{name: "nonliteral key", written: len(offer)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := transportTestNew(t, transportTestLimits())
			guard := &transportLookupGuard{literal: tc.literal}
			probe := &transportLookupProbe{order: &guard.steps, active: true}
			f.transport.SetLookup(probe)
			writer := NewNativeWriter(f.transport)
			proof := transportTestProof(t, f)
			guard.begin = func(transport *Transport, _ []byte, deadline time.Time) (time.Time, error) {
				return deadline, transport.ValidateInputProof(proof, deadline)
			}
			guard.recordErr = tc.recordErr
			guard.beforeRecord = func() {
				if got := f.transport.ComposerLiteralBlocksPreview(nil, false, f.until); got != tc.blocked {
					t.Fatalf("literal boundary at accounting = %t, want %t", got, tc.blocked)
				}
			}
			native := writerTestSink(func(data []byte) (int, error) {
				guard.steps = append(guard.steps, "write")
				if probe.active || f.transport.ValidateInputProof(proof, f.until) == nil || string(data) != offer {
					t.Fatalf("native offer preceded cancellation or proof consumption: active=%t, bytes=%q", probe.active, data)
				}
				if tc.written > 0 {
					if _, err := f.native.Write(data[:tc.written]); err != nil {
						t.Fatal(err)
					}
				}
				if tc.expired {
					f.now = f.until
				}
				return tc.written, tc.writeErr
			})
			_, _ = writer.WriteProgrammatic(native, []byte(offer), guard, f.until)
			if !slices.Equal(guard.steps, []string{"begin", "cancel", "possible", "write", "record"}) ||
				guard.written != tc.written || guard.writeErr != tc.writeErr || f.native.output.bytes != offer[:tc.written] {
				t.Fatalf("callbacks=%q, recorded=%d with %v, child=%q", guard.steps, guard.written, guard.writeErr, f.native.output.bytes)
			}
			if got := f.transport.ComposerLiteralBlocksPreview(nil, false, f.until); got != tc.blocked {
				t.Fatalf("literal boundary after write = %t, want %t", got, tc.blocked)
			}
		})
	}
}

func TestTransportComposerLiteralNeedsFreshOutputAndVerifiedEmptyComposer(t *testing.T) {
	f := transportTestNew(t, transportTestLimits())
	writer := NewNativeWriter(f.transport)
	before := transportTestProof(t, f)
	if before.OutputSequence != 0 {
		t.Fatalf("fixture must exercise a literal written at output sequence zero: %+v", before)
	}
	guard := &transportLookupGuard{literal: true}
	guard.begin = func(transport *Transport, _ []byte, deadline time.Time) (time.Time, error) {
		return deadline, transport.ValidateInputProof(before, deadline)
	}
	if got, err := writer.WriteProgrammatic(&f.native, []byte("literal"), guard, f.until); err != nil || got.State != "complete" {
		t.Fatalf("initial literal write = %+v, %v", got, err)
	}
	sameSequence := transportTestProof(t, f)
	if !f.transport.ComposerLiteralBlocksPreview(sameSequence, true, f.until) {
		t.Fatal("quiet drain with no new child bytes cleared the literal boundary")
	}
	f.native.input.queue("redraw")
	f.tick(t)
	if !f.transport.ComposerLiteralBlocksPreview(sameSequence, true, f.until) {
		t.Fatal("new child bytes made an older proof clear the literal boundary")
	}
	fresh := transportTestProof(t, f)
	if !f.transport.ComposerLiteralBlocksPreview(fresh, false, f.until) {
		t.Fatal("child redraw alone cleared the literal boundary")
	}
	if f.transport.ComposerLiteralBlocksPreview(fresh, true, f.until) {
		t.Fatal("current proof with newer output and verified empty composer left the literal blocked")
	}
	if f.transport.ComposerLiteralBlocksPreview(nil, false, f.until) {
		t.Fatal("literal boundary was not cleared after verification")
	}
}

type transportLookupProbe struct {
	order  *[]string
	active bool
	polls  []time.Time
}

func (p *transportLookupProbe) Poll(at time.Time) {
	*p.order = append(*p.order, "poll")
	p.polls = append(p.polls, at)
}

func (p *transportLookupProbe) Cancel() {
	*p.order = append(*p.order, "cancel")
	p.active = false
}

type transportLookupNative struct {
	*transportTestNative
	onWrite func()
}

func (n *transportLookupNative) Write(p []byte) (int, error) {
	n.onWrite()
	return n.transportTestNative.Write(p)
}

type transportLookupGuard struct {
	writerTestGuard
	literal      bool
	beforeRecord func()
}

func (g *transportLookupGuard) WritesComposerLiteral() bool { return g.literal }

func (g *transportLookupGuard) RecordWriteResult(written int, writeErr error, offered int) error {
	if g.beforeRecord != nil {
		g.beforeRecord()
	}
	return g.writerTestGuard.RecordWriteResult(written, writeErr, offered)
}
