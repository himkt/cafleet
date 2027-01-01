package runner

import (
	"bytes"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
)

const diagnosticEchoTestTimeout = 3 * time.Second

func TestRunnerDiagnosticEchoSaturationPreservesDurableCount(t *testing.T) {
	f := newStoppedResultsFixture(t)
	events := newStoppedResultsServiceEvents(t, f, time.Now().Add(diagnosticEchoTestTimeout))
	release := make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	stderr := &blockedDiagnosticEchoWriter{started: make(chan struct{}), release: release}
	stop, done := events.startDiagnosticEcho(stderr, false)
	recorded := make(chan struct{})
	t.Cleanup(func() {
		unblock()
		awaitDiagnosticEcho(t, recorded, "recorder shutdown")
		stop()
		awaitDiagnosticEcho(t, done, "stderr worker shutdown")
	})

	const source = "event_writer"
	const count = 64
	tail := strings.Repeat("x", 493)
	detail := " line one\nline two\t" + tail + "é "
	wantMessage := "line one line two " + tail
	go func() {
		defer close(recorded)
		events.RecordInputDiagnostic(source, detail)
		select {
		case <-stderr.started:
		case <-release:
			return
		}
		for range count - 1 {
			events.RecordInputDiagnostic(source, detail)
		}
	}()
	awaitDiagnosticEcho(t, stderr.started, "first stderr write")
	awaitDiagnosticEcho(t, recorded, "recording while stderr is blocked")

	deadline := time.NewTimer(diagnosticEchoTestTimeout)
	defer deadline.Stop()
	tick := time.NewTicker(2 * time.Millisecond)
	defer tick.Stop()
	for {
		events.flushDiagnostics()
		entries, err := broker.LatestRunnerDiagnostics(f.reader, f.run.RunID)
		if err != nil {
			t.Fatal(err)
		}
		if len(entries) > 0 {
			got := entries[0]
			if len(entries) != 1 || got.Source != source || got.Message != wantMessage ||
				got.Count > count || got.FirstAt == "" || got.LastAt < got.FirstAt {
				t.Fatalf("durable diagnostics = %+v; want one sanitized entry without overflow", entries)
			}
			if got.Count == count {
				break
			}
		}
		select {
		case <-deadline.C:
			t.Fatalf("durable diagnostics while stderr is blocked = %+v; want count %d", entries, count)
		case <-tick.C:
		}
	}

	stopped := make(chan struct{})
	go func() {
		stop()
		close(stopped)
	}()
	awaitDiagnosticEcho(t, stopped, "closing echo admission while stderr is blocked")
	unblock()
	awaitDiagnosticEcho(t, done, "draining admitted stderr writes")

	first, _, found := strings.Cut(stderr.output.String(), "\n")
	wantLine := "member runtime: " + wantMessage
	if !found || first != wantLine {
		t.Fatalf("first stderr line = %q; want %q and a newline", first, wantLine)
	}
	if got := strings.Count(stderr.output.String(), "\n"); got > 33 {
		t.Fatalf("stderr emitted %d lines; want at most one in flight and 32 queued", got)
	}
}

func TestRunnerDiagnosticEchoSuppressesOnlyPreviewSweepOnTerminal(t *testing.T) {
	for _, tc := range []struct {
		name     string
		terminal bool
	}{
		{name: "redirected"},
		{name: "terminal", terminal: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var events serviceEvents
			var stderr bytes.Buffer
			stop, done := events.startDiagnosticEcho(&stderr, tc.terminal)
			t.Cleanup(stop)

			sources := []string{"event_writer", "observation", "deferred_input", "queue_housekeeping",
				"preview_sweep", "input_result", "permission_answer", "shutdown"}
			var want strings.Builder
			for _, source := range sources {
				events.RecordInputDiagnostic(source, source+" fixture")
				if source != "preview_sweep" || !tc.terminal {
					want.WriteString("member runtime: " + source + " fixture\n")
				}
			}
			stop()
			awaitDiagnosticEcho(t, done, "stderr worker shutdown")
			if got := stderr.String(); got != want.String() {
				t.Fatalf("stderr = %q; want %q", got, want.String())
			}
			if len(events.diagnostics.entries) != len(sources) || events.diagnostics.dropped != 0 {
				t.Fatalf("buffered diagnostics = %+v; want all sources and zero drops", events.diagnostics)
			}
		})
	}
}

type blockedDiagnosticEchoWriter struct {
	started chan struct{}
	release chan struct{}
	output  bytes.Buffer
	writing bool
}

func (w *blockedDiagnosticEchoWriter) Write(p []byte) (int, error) {
	if !w.writing {
		w.writing = true
		close(w.started)
	}
	<-w.release
	return w.output.Write(p)
}

func awaitDiagnosticEcho(t *testing.T, signal <-chan struct{}, operation string) {
	t.Helper()
	timer := time.NewTimer(diagnosticEchoTestTimeout)
	defer timer.Stop()
	select {
	case <-signal:
	case <-timer.C:
		t.Fatalf("timed out waiting for %s", operation)
	}
}
