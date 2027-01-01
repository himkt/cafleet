package mux

import (
	"errors"
	"math"
	"slices"
	"strings"
	"testing"
	"time"
)

func TestMuxPressKeysPreserveOrderAndBackendSpelling(t *testing.T) {
	keys, err := ParsePressKeys(strings.Fields("A a + - ; space ESCAPE Enter Tab backspace Up f12 CTRL+A Shift+Tab"))
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name string
		got  []string
		want string
	}{
		{"canonical", keys.Canonical(), "A a + - ; Space Escape Enter Tab Backspace Up F12 Ctrl+a Shift+Tab"},
		{"tmux", keys.TmuxArguments(), "0x41 0x61 0x2b 0x2d 0x3b Space Escape Enter Tab BSpace Up F12 C-a BTab"},
		{"herdr", keys.HerdrArguments(), "A a plus minus semicolon space esc enter tab backspace up f12 ctrl+a shift+tab"},
	} {
		if !slices.Equal(tc.got, strings.Fields(tc.want)) {
			t.Errorf("%s keys = %q, want %s", tc.name, tc.got, tc.want)
		}
	}
	maximum := slices.Repeat([]string{"a"}, 64)
	if _, err := ParsePressKeys(maximum); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		keys []string
		want string
	}{
		{nil, "press requires between 1 and 64 keys"},
		{append(maximum, "a"), "press requires between 1 and 64 keys"},
		{[]string{"a", strings.Repeat("é", 17)}, "press key at position 2 exceeds 32 UTF-8 bytes"},
		{[]string{"Enter", "F13"}, `invalid press key at position 2: "F13"`},
	} {
		_, err := ParsePressKeys(tc.keys)
		assertMuxCoreError(t, err, tc.want)
	}
}

func TestMuxCoreSelectsServerWithoutRewritingArguments(t *testing.T) {
	for _, tc := range []struct{ backend, flag string }{{"tmux", "-S"}, {"herdr", "--session"}} {
		t.Run(tc.backend, func(t *testing.T) {
			runner := &muxCoreRunner{binary: tc.backend, output: " \n\t"}
			server := CallerServer{Backend: tc.backend, Name: "server name $"}
			now := time.Now()
			core := NewCore(server, runner, nil, func() time.Time { return now })
			if err := core.EnsureAvailable(); err != nil {
				t.Fatal(err)
			}
			args := []string{"send-keys", "", "space ; $"}
			argv := core.Argv(tc.backend, args...)
			want := append([]string{tc.backend, tc.flag, server.Name}, args...)
			if err := core.SendKeys(argv, now.Add(time.Second)); err != nil {
				t.Fatal(err)
			}
			if len(runner.calls) != 1 || !slices.Equal(runner.calls[0].argv, want) || runner.calls[0].timeout != time.Second {
				t.Fatalf("command calls = %+v, want argv %q within one second", runner.calls, want)
			}
			runner.binary = ""
			assertMuxCoreError(t, core.EnsureAvailable(), tc.backend+" binary not found on PATH")
		})
	}
}

func TestMuxCoreReportsWhetherFailedCommandsCanHaveEffects(t *testing.T) {
	for _, tc := range []struct {
		name, output, message string
		runErr                error
		started               bool
	}{
		{"missing binary", "", "tmux binary not found: tmux", &RunFailure{Kind: RunBinaryNotFound, Detail: "tmux"}, false},
		{"launch error", "", "tmux command was not started: spawn denied: tmux -S s send-keys", &RunFailure{Kind: RunNotStarted, Detail: "spawn denied"}, false},
		{"timeout", "", "tmux command timed out at the pane input deadline: tmux -S s send-keys", &RunFailure{Kind: RunTimeout}, true},
		{"nonzero exit", "", "tmux command failed: tmux -S s send-keys\nstderr: refusal", &RunFailure{Kind: RunFailed, Detail: " refusal\n"}, true},
		{"nonblank acknowledgment", "unexpected", "tmux key acknowledgment was unreadable", nil, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			runner := &muxCoreRunner{output: tc.output, err: tc.runErr}
			now := time.Now()
			core := NewCore(CallerServer{Backend: "tmux", Name: "s"}, runner, nil, func() time.Time { return now })
			argv := core.Argv("tmux", "send-keys")
			err := core.SendKeys(argv, now.Add(time.Second))
			assertMuxCoreError(t, err, tc.message)
			var failure *Error
			if !errors.As(err, &failure) || failure.SubmissionStarted != tc.started || failure.Cleanup != nil {
				t.Fatalf("key write outcome = %+v, started = %t", failure, tc.started)
			}
			if tc.runErr == nil {
				return
			}
			_, err = core.RunCreatingPane(argv)
			if !errors.As(err, &failure) || failure.SubmissionStarted {
				t.Fatalf("pane creation outcome = %+v", failure)
			}
			if tc.started {
				if failure.Cleanup == nil || failure.Cleanup.Kind != CleanupUnknown {
					t.Fatalf("started pane creation cleanup = %+v, want unknown", failure.Cleanup)
				}
				assertMuxCoreError(t, err, tc.message+"\npane ID unknown; pane cleanup unconfirmed")
			} else if failure.Cleanup != nil {
				t.Fatalf("prelaunch refusal carried cleanup %+v", failure.Cleanup)
			}
		})
	}
}

func TestMuxCloseSuppressesOnlyBackendMissingPaneFailure(t *testing.T) {
	runner := &muxCoreRunner{err: &RunFailure{Kind: RunFailed, Detail: "missing pane"}}
	core := NewCore(CallerServer{Backend: "tmux", Name: "s"}, runner, func(stderr string) bool { return stderr == "missing pane" }, time.Now)
	argv := core.Argv("tmux", "kill-pane", "-t", "%2")
	if err := core.RunToleratingMissing(argv); err != nil {
		t.Fatal(err)
	}
	runner.err = &RunFailure{Kind: RunFailed, Detail: "access denied"}
	assertMuxCoreError(t, core.RunToleratingMissing(argv), "tmux command failed: tmux -S s kill-pane -t %2\nstderr: access denied")
	runner.err = &RunFailure{Kind: RunNotStarted, Detail: "missing pane"}
	assertMuxCoreError(t, core.RunToleratingMissing(argv), "tmux command was not started: missing pane: tmux -S s kill-pane -t %2")
}

func TestMuxDeadlineBoundsNativeCallsAndRefusesExpiredWork(t *testing.T) {
	now := time.Now()
	deadline := now.Add(20 * time.Second)
	clock := func() time.Time { return now }
	runner := &muxCoreRunner{}
	bounded := WithDeadline(runner, deadline, clock)
	argv := []string{"herdr", "--session", "test", "pane", "list"}
	if _, err := bounded.RunFor(argv, 30*time.Second); err != nil {
		t.Fatal(err)
	}
	now = now.Add(7 * time.Second)
	if _, err := bounded.Run(argv); err != nil {
		t.Fatal(err)
	}
	if _, err := bounded.RunFor(argv, 500*time.Millisecond); err != nil {
		t.Fatal(err)
	}
	now = deadline
	_, err := bounded.Run(argv)
	var failure *RunFailure
	if !errors.As(err, &failure) || failure.Kind != RunNotStarted || failure.Detail != "command deadline expired before launch" {
		t.Fatalf("expired command returned %v", err)
	}
	core := NewCore(CallerServer{Backend: "herdr", Name: "test"}, runner, nil, clock)
	assertMuxCoreError(t, core.SendKeys(argv, deadline), "operation exceeded its deadline")
	var durations []time.Duration
	for _, call := range runner.calls {
		durations = append(durations, call.timeout)
	}
	if want := []time.Duration{20 * time.Second, 13 * time.Second, 500 * time.Millisecond}; !slices.Equal(durations, want) {
		t.Fatalf("native timeout sequence = %v, want %v", durations, want)
	}
}

func TestMuxCaptureDiscardsOnlyVisuallyBlankTailBeforeSelectingRows(t *testing.T) {
	reader := &muxCorePanes{capture: "old\nfirst\n\nx\rY\n\x1b[31m  \x1b[0m\n"}
	_, err := CapturePane(reader, "%5", 0)
	assertMuxCoreError(t, err, "capture_pane: lines must be positive, got 0")
	if len(reader.depths) != 0 {
		t.Fatal("nonpositive count reached the pane reader")
	}
	for _, tc := range []struct {
		lines int64
		want  string
	}{
		{3, "first\n\nx\rY"},
		{math.MaxInt64, "old\nfirst\n\nx\rY"},
	} {
		got, err := CapturePane(reader, "%5", tc.lines)
		if err != nil || got != tc.want {
			t.Fatalf("capture %d = %q, error %v, want %q", tc.lines, got, err, tc.want)
		}
	}
	if !slices.Equal(reader.depths, []uint64{1003, uint64(math.MaxInt64) + 1000}) || !slices.Equal(reader.readPanes, []string{"%5", "%5"}) {
		t.Fatalf("observed captures = %v at depths %v", reader.readPanes, reader.depths)
	}
}

func TestMuxOwnedPaneCleanupChecksRecordedPlacement(t *testing.T) {
	target := PaneContext{PaneID: "%2", Session: "main", WindowID: "@1"}
	for _, tc := range []struct {
		name, mismatch string
		live           *PaneContext
		wantClose      bool
	}{
		{"matched", "", &target, true},
		{"missing", "pane %2 is missing or has changed placement in window @1", nil, false},
		{"foreign pane", "pane %2 is missing or has changed placement in window @1", &PaneContext{PaneID: "%22", Session: "main", WindowID: "@1"}, false},
		{"moved window", "pane %2 is missing or has changed placement in window @1", &PaneContext{PaneID: "%2", Session: "main", WindowID: "@2"}, false},
		{"moved session", "pane %2 is missing or has changed placement in window @1", &PaneContext{PaneID: "%2", Session: "other", WindowID: "@1"}, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			backend := &muxCorePanes{context: tc.live}
			err := RequirePaneContext(backend, target)
			if tc.mismatch != "" {
				assertMuxCoreError(t, err, tc.mismatch)
			} else if err != nil {
				t.Fatal(err)
			}
			err = CloseOwnedPane(backend, target)
			if !tc.wantClose && tc.live != nil {
				assertMuxCoreError(t, err, "pane %2 has changed placement in window @1")
			} else if err != nil {
				t.Fatal(err)
			}
			var closed []string
			if tc.wantClose {
				closed = []string{target.PaneID}
			}
			if !slices.Equal(backend.closed, closed) || !slices.Equal(backend.inspected, []string{target.PaneID, target.PaneID}) {
				t.Fatalf("inspected %v, closed %v, want closes %v", backend.inspected, backend.closed, closed)
			}
		})
	}
}

func TestMuxPaneOwnershipDistinguishesCloseAndRestorationFailures(t *testing.T) {
	for _, tc := range []struct {
		name, message        string
		restoreErr, closeErr error
		want                 PaneCleanup
	}{
		{"closed", "launch failed", nil, nil, PaneCleanup{Kind: CleanupAttempted, PaneID: "%9"}},
		{"close failure", "launch failed\ncleanup failed for pane %9: close denied", nil, errors.New("close denied"), PaneCleanup{Kind: CleanupAttempted, PaneID: "%9", Detail: "close denied"}},
		{"restoration failure", "launch failed\npane %9 was closed; layout restoration failed: restore denied", errors.New("restore denied"), nil, PaneCleanup{Kind: CleanupClosedWithRestorationFailure, PaneID: "%9", Detail: "restore denied"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var closed []string
			ownership := OwnPane("%9", func(pane string) (error, error) {
				closed = append(closed, pane)
				return tc.restoreErr, tc.closeErr
			})
			cleanup := ownership.Rollback()
			if cleanup != tc.want || !slices.Equal(closed, []string{"%9"}) {
				t.Fatalf("cleanup = %+v, closed %v, want %+v", cleanup, closed, tc.want)
			}
			assertMuxCoreError(t, &Error{Message: "launch failed", Cleanup: &cleanup}, tc.message)
		})
	}
	ownership := OwnPane("%10", func(string) (error, error) {
		t.Fatal("transferring ownership ran cleanup")
		return nil, nil
	})
	if pane := ownership.Finish(); pane != "%10" {
		t.Fatalf("transferred pane = %q, want %%10", pane)
	}
	if name := MemberPaneName(21, "helper (Go)"); name != "21 - helper (Go)" {
		t.Fatalf("member pane name = %q", name)
	}
}

type muxCoreCall struct {
	argv    []string
	timeout time.Duration
}

type muxCoreRunner struct {
	binary, output string
	err            error
	calls          []muxCoreCall
}

func (runner *muxCoreRunner) BinaryExists(name string) bool { return runner.binary == name }

func (runner *muxCoreRunner) Run(argv []string) (string, error) {
	return runner.RunFor(argv, 0)
}

func (runner *muxCoreRunner) RunFor(argv []string, timeout time.Duration) (string, error) {
	runner.calls = append(runner.calls, muxCoreCall{argv: slices.Clone(argv), timeout: timeout})
	return runner.output, runner.err
}

type muxCorePanes struct {
	capture                      string
	depths                       []uint64
	context                      *PaneContext
	readPanes, inspected, closed []string
}

func (panes *muxCorePanes) ReadPane(pane string, depth uint64) (string, error) {
	panes.readPanes = append(panes.readPanes, pane)
	panes.depths = append(panes.depths, depth)
	return panes.capture, nil
}

func (panes *muxCorePanes) PaneContext(pane string) (*PaneContext, error) {
	panes.inspected = append(panes.inspected, pane)
	return panes.context, nil
}

func (panes *muxCorePanes) ClosePane(pane string) error {
	panes.closed = append(panes.closed, pane)
	return nil
}

func assertMuxCoreError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
