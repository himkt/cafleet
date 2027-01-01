package lifecycle

import (
	"encoding/json"
	"errors"
	"math"
	"slices"
	"testing"
	"time"
)

func TestShutdownDeadlinesKeepOriginalStartAndTightestLimit(t *testing.T) {
	start := time.Now()
	base := NewShutdownDeadlines(start, time.Second)
	clipped := base.Clipped(start.Add(3500 * time.Millisecond))
	for _, tc := range []struct {
		name string
		got  ShutdownDeadlines
		want []time.Duration
	}{
		{"original", base, []time.Duration{2 * time.Second, 3 * time.Second, 4 * time.Second}},
		{"storage clipped", clipped, []time.Duration{2 * time.Second, 3 * time.Second, 3500 * time.Millisecond}},
		{"wider second ceiling", clipped.Clipped(start.Add(5 * time.Second)), []time.Duration{2 * time.Second, 3 * time.Second, 3500 * time.Millisecond}},
		{"earlier second ceiling", clipped.Clipped(start.Add(2500 * time.Millisecond)), []time.Duration{2 * time.Second, 2500 * time.Millisecond, 2500 * time.Millisecond}},
		{"already elapsed ceiling", base.Clipped(start.Add(-time.Millisecond)), []time.Duration{-time.Millisecond, -time.Millisecond, -time.Millisecond}},
	} {
		got := []time.Duration{tc.got.ChildDeadline().Sub(start), tc.got.DisplayDeadline().Sub(start), tc.got.StorageDeadline().Sub(start)}
		if !slices.Equal(got, tc.want) {
			t.Errorf("%s: deadlines %v, want %v", tc.name, got, tc.want)
		}
	}
}

func TestRunnerExitStatusKeepsNativeOutcomeSeparateFromCleanup(t *testing.T) {
	for _, tc := range []struct {
		name     string
		native   *ChildExit
		complete bool
		status   int32
		message  string
	}{
		{"zero exit", shutdownTestCode(0), true, 0, ""},
		{"zero exit with incomplete cleanup", shutdownTestCode(0), false, 1, ""},
		{"nonzero exit with incomplete cleanup", shutdownTestCode(7), false, 7, ""},
		{"signal exit", shutdownTestSignal(15), true, 143, ""},
		{"signal with incomplete cleanup", shutdownTestSignal(15), false, 143, ""},
		{"unconfirmed exit with incomplete cleanup", nil, false, 1, ""},
		{"unconfirmed exit with complete cleanup", nil, true, 0, "complete cleanup requires actual native status"},
		{"negative code", shutdownTestCode(-1), true, 0, "negative native exit code"},
		{"zero signal", shutdownTestSignal(0), false, 0, "positive native signal required"},
		{"negative signal", shutdownTestSignal(-1), true, 0, "positive native signal required"},
		{"signal overflow", shutdownTestSignal(math.MaxInt32 - 127), true, 0, "native exit signal overflow"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			status, err := RunnerExitStatus(tc.native, tc.complete)
			if tc.message != "" {
				if err == nil || err.Error() != tc.message {
					t.Fatalf("error = %v, want %q", err, tc.message)
				}
			} else if err != nil || status != tc.status {
				t.Fatalf("exit status = %d, error %v, want %d", status, err, tc.status)
			}
		})
	}
}

func TestShutdownOutcomeAndNativeCauseKeepRustJSONShape(t *testing.T) {
	code := shutdownTestCode(7)
	signal := shutdownTestSignal(9)
	assertShutdownJSON(t, code.Cause(), `{"kind":"native_exit","exit_code":7,"exit_signal":null}`)
	assertShutdownJSON(t, signal.Cause(), `{"kind":"native_exit","exit_code":null,"exit_signal":9}`)
	outcome := NewShutdownOutcome(code, nil)
	assertShutdownJSON(t, outcome, `{"native_exit":{"Code":7},"cleanup_state":"complete","diagnostics":[]}`)
	outcome.Fail("first")
	outcome.Fail("second")
	assertShutdownJSON(t, outcome, `{"native_exit":{"Code":7},"cleanup_state":"incomplete","diagnostics":["first","second"]}`)
	outcome = NewShutdownOutcome(signal, []string{"pending"})
	assertShutdownJSON(t, outcome, `{"native_exit":{"Signal":9},"cleanup_state":"incomplete","diagnostics":["pending"]}`)
	outcome = NewShutdownOutcome(nil, nil)
	assertShutdownJSON(t, outcome, `{"native_exit":null,"cleanup_state":"complete","diagnostics":[]}`)
}

func TestShutdownOrdersCleanupAndUsesOriginalDeadlines(t *testing.T) {
	start := time.Now()
	deadlines := NewShutdownDeadlines(start, time.Second).Clipped(start.Add(3500 * time.Millisecond))
	host := &shutdownTestHost{
		now: start.Add(time.Second), restoredAt: deadlines.StorageDeadline(), spawned: true,
		failures: map[string]string{"term": "term failed"}, final: shutdownTestSignal(9),
		dropped: 13, pending: 2, unsaved: 3,
	}
	outcome := Shutdown(host, deadlines, nil)
	assertShutdownSequence(t, host, deadlines)
	assertShutdownExit(t, outcome.NativeExit, shutdownTestSignal(9))
	assertShutdownExit(t, host.recorded, shutdownTestSignal(9))
	want := []string{"term failed", "display truncated: 13 undelivered bytes", "pending events=2 unsaved observation gap=3"}
	if outcome.CleanupState != "incomplete" || !slices.Equal(outcome.Diagnostics, want) {
		t.Fatalf("outcome = %+v, want incomplete with %q", outcome, want)
	}
}

func TestShutdownPreservesFirstExitAndAggregatesDiagnosticsInStageOrder(t *testing.T) {
	start := time.Now()
	deadlines := NewShutdownDeadlines(start, time.Second)
	initial := shutdownTestCode(7)
	host := &shutdownTestHost{
		now: start, restoredAt: deadlines.StorageDeadline().Add(time.Nanosecond), spawned: true,
		drained: shutdownTestCode(8), final: shutdownTestSignal(9), dropped: 5, unsaved: 1,
		failures: map[string]string{"term": "term failed", "kill": "kill failed", "close": "PTY close failed", "restore": "restore failed"},
	}
	outcome := Shutdown(host, deadlines, initial)
	assertShutdownSequence(t, host, deadlines)
	assertShutdownExit(t, outcome.NativeExit, initial)
	assertShutdownExit(t, host.recorded, initial)
	want := []string{
		"term failed", "conflicting native exit status", "kill failed", "PTY close failed",
		"conflicting final native exit status", "restore failed", "shutdown exceeded its original storage deadline",
		"display truncated: 5 undelivered bytes", "pending events=0 unsaved observation gap=1",
	}
	if outcome.CleanupState != "incomplete" || !slices.Equal(outcome.Diagnostics, want) {
		t.Fatalf("outcome = %+v, want incomplete with %q", outcome, want)
	}
}

func TestShutdownDistinguishesNeverSpawnedAndUnconfirmedNativeExit(t *testing.T) {
	start := time.Now()
	deadlines := NewShutdownDeadlines(start, time.Second)
	for _, tc := range []struct {
		name, state string
		spawned     bool
		failures    map[string]string
		diagnostics []string
	}{
		{"never spawned", "complete", false, nil, nil},
		{"spawned without exit", "incomplete", true, nil, []string{"native exit remains unconfirmed"}},
		{"drain, display, exit and storage errors", "incomplete", true,
			map[string]string{"drain": "drain failed", "flush": "display failed", "final": "exit query failed", "events": "storage failed"},
			[]string{"drain failed", "display failed", "exit query failed", "storage failed", "native exit remains unconfirmed"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			host := &shutdownTestHost{now: start, restoredAt: deadlines.StorageDeadline(), spawned: tc.spawned, failures: tc.failures}
			outcome := Shutdown(host, deadlines, nil)
			assertShutdownSequence(t, host, deadlines)
			if outcome.NativeExit != nil || host.recorded != nil || outcome.CleanupState != tc.state || !slices.Equal(outcome.Diagnostics, tc.diagnostics) {
				t.Fatalf("outcome = %+v, event exit = %v, want %s with %q", outcome, host.recorded, tc.state, tc.diagnostics)
			}
		})
	}
}

type shutdownTestHost struct {
	now, restoredAt           time.Time
	spawned                   bool
	failures                  map[string]string
	drained, final, recorded  *ChildExit
	dropped, pending, unsaved uint64
	calls                     []string
	deadlines                 []time.Time
}

func (host *shutdownTestHost) Now() time.Time                 { return host.now }
func (host *shutdownTestHost) GateProgrammaticInput()         { host.calls = append(host.calls, "gate") }
func (host *shutdownTestHost) TermVerifiedDescendants() error { return host.step("term") }
func (host *shutdownTestHost) KillVerifiedSurvivors() error   { return host.step("kill") }
func (host *shutdownTestHost) ClosePTY() error                { return host.step("close") }
func (host *shutdownTestHost) NativeWasSpawned() bool         { return host.spawned }
func (host *shutdownTestHost) FinalNativeExit() (*ChildExit, error) {
	return host.final, host.step("final")
}

func (host *shutdownTestHost) DrainAndReapUntil(deadline time.Time) (*ChildExit, error) {
	host.deadlines = append(host.deadlines, deadline)
	host.now = deadline
	return host.drained, host.step("drain")
}

func (host *shutdownTestHost) FlushDisplayUntil(deadline time.Time) (uint64, error) {
	host.deadlines = append(host.deadlines, deadline)
	host.now = deadline
	return host.dropped, host.step("flush")
}

func (host *shutdownTestHost) FinishEventsUntil(deadline time.Time, native *ChildExit) (uint64, uint64, error) {
	host.deadlines = append(host.deadlines, deadline)
	host.recorded = native
	return host.pending, host.unsaved, host.step("events")
}

func (host *shutdownTestHost) RestoreTerminal() error {
	host.now = host.restoredAt
	return host.step("restore")
}

func (host *shutdownTestHost) step(name string) error {
	host.calls = append(host.calls, name)
	if message := host.failures[name]; message != "" {
		return errors.New(message)
	}
	return nil
}

func shutdownTestCode(code int32) *ChildExit { return &ChildExit{Kind: ChildExitCode, Value: code} }
func shutdownTestSignal(signal int32) *ChildExit {
	return &ChildExit{Kind: ChildExitSignal, Value: signal}
}

func assertShutdownSequence(t *testing.T, host *shutdownTestHost, deadlines ShutdownDeadlines) {
	t.Helper()
	want := []string{"gate", "term", "drain", "kill", "close", "flush", "final", "events", "restore"}
	if !slices.Equal(host.calls, want) {
		t.Fatalf("shutdown called %v, want %v", host.calls, want)
	}
	boundaries := []time.Time{deadlines.ChildDeadline(), deadlines.DisplayDeadline(), deadlines.StorageDeadline()}
	if !slices.EqualFunc(host.deadlines, boundaries, time.Time.Equal) {
		t.Fatalf("shutdown observed deadlines %v, want %v", host.deadlines, boundaries)
	}
}

func assertShutdownExit(t *testing.T, got, want *ChildExit) {
	t.Helper()
	if got == nil || *got != *want {
		t.Fatalf("exit = %+v, want %+v", got, want)
	}
}

func assertShutdownJSON(t *testing.T, value any, want string) {
	t.Helper()
	got, err := json.Marshal(value)
	if err != nil || string(got) != want {
		t.Fatalf("shutdown JSON = %s, error %v, want %s", got, err, want)
	}
}
