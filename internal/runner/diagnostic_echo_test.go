package runner

import (
	"bytes"
	"strings"
	"testing"
	"time"
)

const diagnosticEchoTestTimeout = 3 * time.Second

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
