package mux

import (
	"errors"
	"testing"
)

func TestSystemRunnerDoesNotSpawnAtZeroBudget(t *testing.T) {
	got, err := (SystemRunner{}).RunFor([]string{"tmux"}, 0)
	assertSystemFailure(t, got, err, RunNotStarted, "command deadline expired before launch")
}

func assertSystemFailure(t *testing.T, out string, err error, kind RunFailureKind, detail string) {
	t.Helper()
	var failure *RunFailure
	if !errors.As(err, &failure) {
		t.Fatalf("Run returned %d output bytes and %v, want failure kind %v", len(out), err, kind)
	}
	if failure.Kind != kind || failure.Detail != detail || out != "" {
		t.Fatalf("Run returned %d output bytes, kind %v, detail %.120q (%d bytes); want empty output, kind %v, detail %.120q (%d bytes)",
			len(out), failure.Kind, failure.Detail, len(failure.Detail), kind, detail, len(detail))
	}
}
