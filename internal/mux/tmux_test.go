package mux

import (
	"errors"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
)

const (
	tmuxTestSocket        = "/tmp/tmux test,socket"
	tmuxTestContextFormat = "#{session_name}|#{window_id}|#{pane_id}"
	tmuxTestLayoutFormat  = "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"
)

func TestTmuxPaneReadsRequireTheRequestedPane(t *testing.T) {
	for _, tc := range []struct {
		name, reply string
		pid         int64
		invalid     bool
	}{
		{name: "matching PID", reply: "%3|47\n", pid: 47},
		{name: "missing pane", reply: "|"},
		{name: "different pane", reply: "%30|47"},
		{name: "nonpositive PID", reply: "%3|0", invalid: true},
		{name: "malformed PID", reply: "%3|x", invalid: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			adapter := tmuxTestAdapter(t, tmuxTestReply(tc.reply, "display-message", "-p", "-t", "%3", "#{pane_id}|#{pane_pid}"))
			got, err := adapter.PaneProcess("%3")
			switch {
			case tc.invalid:
				tmuxTestErrorContains(t, err, "unexpected tmux display-message output")
			case tc.pid == 0:
				if err != nil || got != nil {
					t.Fatalf("pane process = %v, %v; want missing pane", got, err)
				}
			default:
				if err != nil || got == nil || *got != tc.pid {
					t.Fatalf("pane process = %v, %v; want PID %d", got, err, tc.pid)
				}
			}
		})
	}
	adapter := tmuxTestAdapter(t,
		tmuxTestPaneContext("%3", "main|@4|%3\n"),
		tmuxTestPaneContext("%3", "main|@4|%30\n"),
		tmuxTestPaneContext("%3", "main|@4"),
	)
	want := &PaneContext{PaneID: "%3", Session: "main", WindowID: "@4"}
	if got, err := adapter.PaneContext("%3"); err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("pane context = %+v, %v; want %+v", got, err, want)
	}
	if got, err := adapter.PaneContext("%3"); err != nil || got != nil {
		t.Fatalf("foreign pane context = %+v, %v; want missing pane", got, err)
	}
	_, err := adapter.PaneContext("%3")
	tmuxTestErrorContains(t, err, "unexpected tmux display-message output")
}

func TestTmuxWindowNamePreservesBytesForConcreteID(t *testing.T) {
	for _, tc := range []struct {
		reply, want string
		invalid     bool
	}{
		{reply: "@1|a|b\r\nc\n", want: "a|b\r\nc"},
		{reply: "@1|\n", want: ""},
		{reply: "@2|a|b\r\nc\n", invalid: true},
		{reply: "@1\n", invalid: true},
	} {
		t.Run(tc.reply, func(t *testing.T) {
			adapter := tmuxTestAdapter(t, tmuxTestReply(tc.reply, "display-message", "-p", "-t", "@1", "#{window_id}|#{window_name}"))
			got, err := adapter.WindowName("@1")
			if tc.invalid {
				tmuxTestErrorContains(t, err, "unexpected tmux display-message output")
			} else if err != nil || got != tc.want {
				t.Fatalf("window name = %q, %v; want %q", got, err, tc.want)
			}
		})
	}
}

func TestTmuxCaptureUsesANSIHistoryAndPreservesVisibleBytes(t *testing.T) {
	raw := "old\nfirst\n\nx\rY\n\x1b[31m  \x1b[0m\n"
	adapter := tmuxTestAdapter(t, tmuxTestReply(raw, "capture-pane", "-p", "-e", "-t", "%5", "-S", "-1003"))
	got, err := CapturePane(adapter, "%5", 3)
	if err != nil || got != "first\n\nx\rY" {
		t.Fatalf("capture = %q, %v; want the last three visible rows with original bytes", got, err)
	}
}

func TestTmuxLayoutRevalidatesFirstAnchorAndDerivesGeometry(t *testing.T) {
	const listing = "%20|0|0|60|25|51\r\n%21|0|26|60|25|51\n%22|61|0|59|51|51\n"
	t.Run("recorded window", func(t *testing.T) {
		adapter := tmuxTestAdapter(t, tmuxTestPaneContext("%20", "main|@4|%20"), tmuxTestLayout("@4", listing))
		got, err := adapter.WindowLayout("main", "@4", []string{"%20", "%21"})
		want := WindowLayout{
			Area: Rect{Width: 120, Height: 51}, Gap: 1,
			Panes: []PaneRect{
				{PaneID: "%20", Rect: Rect{Width: 60, Height: 25}},
				{PaneID: "%21", Rect: Rect{Y: 26, Width: 60, Height: 25}},
				{PaneID: "%22", Rect: Rect{X: 61, Width: 59, Height: 51}},
			},
		}
		if err != nil || !reflect.DeepEqual(got, want) {
			t.Fatalf("layout = %+v, %v; want %+v", got, err, want)
		}
	})
	t.Run("anchor moved", func(t *testing.T) {
		adapter := tmuxTestAdapter(t, tmuxTestPaneContext("%20", "other|@4|%20"))
		_, err := adapter.WindowLayout("main", "@4", []string{"%20"})
		tmuxTestErrorContains(t, err, "changed placement")
	})
	t.Run("inconsistent window height", func(t *testing.T) {
		bad := strings.Replace(listing, "%22|61|0|59|51|51", "%22|61|0|59|51|52", 1)
		adapter := tmuxTestAdapter(t, tmuxTestPaneContext("%20", "main|@4|%20"), tmuxTestLayout("@4", bad))
		_, err := adapter.WindowLayout("main", "@4", []string{"%20"})
		tmuxTestErrorContains(t, err, "unexpected tmux list-panes output")
	})
}

func TestTmuxNewWindowPreservesArgvDespiteTitleFailure(t *testing.T) {
	target := NewWindowTarget{Session: "main", WindowName: "worker name"}
	command := []string{"run", "two words", "", "literal ; $HOME"}
	args := append([]string{
		"new-window", "-d", "-t", "main:", "-n", "worker name", "-c", "/work dir",
		"-P", "-F", "#{window_id}|#{pane_id}",
	}, command...)
	adapter := tmuxTestAdapter(t,
		tmuxTestReply("@4|%3\n", args...),
		tmuxTestPaneContext("%3", "main|@4|%3"),
		tmuxTestFailure(RunFailed, "title denied", "select-pane", "-t", "%3", "-T", "title with spaces"),
	)
	got, err := adapter.SpawnMemberPane(target, "title with spaces", "/work dir", command)
	if want := (SpawnedPane{WindowID: "@4", PaneID: "%3"}); err != nil || got != want {
		t.Fatalf("new window = %+v, %v; want %+v", got, err, want)
	}
}

func TestTmuxFailedCreationReportsWhetherCleanupIsUnconfirmed(t *testing.T) {
	target := NewWindowTarget{Session: "main", WindowName: "worker"}
	args := []string{"new-window", "-d", "-t", "main:", "-n", "worker", "-c", "/wd", "-P", "-F", "#{window_id}|#{pane_id}"}
	for _, tc := range []struct {
		name    string
		calls   []tmuxTestCall
		unknown bool
	}{
		{"invalid ID", []tmuxTestCall{tmuxTestReply("@4|%x", args...)}, true},
		{"started failure", []tmuxTestCall{tmuxTestFailure(RunFailed, "lost server", args...)}, true},
		{"launch refused", []tmuxTestCall{tmuxTestFailure(RunNotStarted, "spawn denied", args...)}, false},
		{"spawned pane cannot be verified", []tmuxTestCall{
			tmuxTestReply("@4|%3", args...), tmuxTestPaneContext("%3", "main|@5|%3"),
		}, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			adapter := tmuxTestAdapter(t, tc.calls...)
			_, err := adapter.SpawnMemberPane(target, "title", "/wd", nil)
			tmuxTestCleanup(t, err, tc.unknown)
		})
	}
}

func TestTmuxSplitRevalidatesBottomAndEqualizesOnlyChangedStack(t *testing.T) {
	target := ColumnTarget{
		Session: "main", WindowID: "@1", ManagedPanes: []string{"%0", "%2", "%1", "%4", "%5"},
		Split: ColumnSplit{Direction: SplitBelow, Anchor: "%2"},
	}
	const left = "%0|0|0|60|16|51\n%4|0|17|60|16|51\n%5|0|34|60|17|51\n"
	const before = left + "%2|61|26|59|25|51\n%1|61|0|59|25|51\n"
	const reordered = left + "%1|61|26|59|25|51\n%2|61|0|59|25|51\n"
	const after = left + "%1|61|0|59|25|51\n%2|61|26|59|12|51\n%3|61|39|59|12|51\n"
	identity := tmuxTestPaneContext("%0", "main|@1|%0")
	newPane := tmuxTestReply("%3", "split-window", "-v", "-d", "-t", "%2", "-P", "-F", "#{pane_id}", "run")
	t.Run("bottom changed", func(t *testing.T) {
		adapter := tmuxTestAdapter(t, identity, tmuxTestLayout("@1", reordered))
		_, err := adapter.SpawnMemberPane(target, "title", "/wd", []string{"run"})
		tmuxTestErrorContains(t, err, "failed split revalidation")
		tmuxTestCleanup(t, err, false)
	})
	t.Run("bottom matched", func(t *testing.T) {
		adapter := tmuxTestAdapter(t, identity, tmuxTestLayout("@1", before),
			newPane, tmuxTestPaneContext("%3", "main|@1|%3"),
			tmuxTestReply("", "select-pane", "-t", "%3", "-T", "title"),
			tmuxTestLayout("@1", after), tmuxTestReply("", "select-layout", "-E", "-t", "%1"),
		)
		got, err := adapter.SpawnMemberPane(target, "title", "/wd", []string{"run"})
		if want := (SpawnedPane{WindowID: "@1", PaneID: "%3"}); err != nil || got != want {
			t.Fatalf("vertical split = %+v, %v; want %+v", got, err, want)
		}
	})
	t.Run("split reports an already managed pane", func(t *testing.T) {
		duplicate := newPane
		duplicate.out = "%2"
		adapter := tmuxTestAdapter(t, identity, tmuxTestLayout("@1", before), duplicate)
		_, err := adapter.SpawnMemberPane(target, "title", "/wd", []string{"run"})
		tmuxTestErrorContains(t, err, "tmux split returned a managed pane ID")
		tmuxTestCleanup(t, err, true)
	})
}

func TestTmuxRightSplitUsesFullHeightAndHalfWidth(t *testing.T) {
	target := ColumnTarget{
		Session: "main", WindowID: "@1", ManagedPanes: []string{"%0"},
		Split: ColumnSplit{Direction: SplitRightOf, Anchor: "%0"},
	}
	adapter := tmuxTestAdapter(t,
		tmuxTestPaneContext("%0", "main|@1|%0"),
		tmuxTestLayout("@1", "%0|0|0|120|51|51\n"),
		tmuxTestReply("%1", "split-window", "-h", "-f", "-l", "50%", "-d", "-t", "%0", "-P", "-F", "#{pane_id}", "run", "two words"),
		tmuxTestPaneContext("%1", "main|@1|%1"),
		tmuxTestReply("", "select-pane", "-t", "%1", "-T", "title"),
		tmuxTestLayout("@1", "%0|0|0|60|51|51\n%1|61|0|59|51|51\n"),
	)
	got, err := adapter.SpawnMemberPane(target, "title", "/wd", []string{"run", "two words"})
	if want := (SpawnedPane{WindowID: "@1", PaneID: "%1"}); err != nil || got != want {
		t.Fatalf("right split = %+v, %v; want %+v", got, err, want)
	}
}

func TestTmuxCloseAndRestorationRespectTargetAndOwnership(t *testing.T) {
	const mixed = "%20|0|0|60|25|51\r\n%21|0|26|60|25|51\n%22|61|0|59|51|51\n"
	t.Run("close runs only kill-pane", func(t *testing.T) {
		adapter := tmuxTestAdapter(t, tmuxTestReply("", "kill-pane", "-t", "%7"))
		if err := adapter.ClosePane("%7"); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("only missing pane errors are tolerated", func(t *testing.T) {
		adapter := tmuxTestAdapter(t,
			tmuxTestFailure(RunFailed, "No Such Pane: %7", "kill-pane", "-t", "%7"),
			tmuxTestFailure(RunFailed, "can't find pane: %7", "kill-pane", "-t", "%7"),
			tmuxTestFailure(RunFailed, "denied", "kill-pane", "-t", "%7"),
		)
		for range 2 {
			if err := adapter.ClosePane("%7"); err != nil {
				t.Fatal(err)
			}
		}
		tmuxTestErrorContains(t, adapter.ClosePane("%7"), "stderr: denied")
	})
	t.Run("restore only fully managed layout", func(t *testing.T) {
		adapter := tmuxTestAdapter(t,
			tmuxTestLayout("@4", mixed), tmuxTestReply("", "select-layout", "-E", "-t", "%20"),
			tmuxTestLayout("@4", mixed),
		)
		if err := adapter.RestoreAfterClose("@4", []string{"%20", "%21", "%22"}, nil); err != nil {
			t.Fatal(err)
		}
		if err := adapter.RestoreAfterClose("@4", []string{"%20", "%21"}, nil); err == nil {
			t.Fatal("restored a window containing an unmanaged pane")
		}
	})
	t.Run("missing window with and without remaining panes", func(t *testing.T) {
		missing := tmuxTestFailure(RunFailed, "can't find window: @4", "list-panes", "-t", "@4", "-F", tmuxTestLayoutFormat)
		adapter := tmuxTestAdapter(t, missing, missing)
		if err := adapter.RestoreAfterClose("@4", nil, nil); err != nil {
			t.Fatal(err)
		}
		tmuxTestErrorContains(t, adapter.RestoreAfterClose("@4", []string{"%20"}, nil), "missing tmux window @4")
	})
}

func TestTmuxKeyTargetAndWriteUseBoundedLiteralArgv(t *testing.T) {
	const format = "#{pane_id}|#{window_id}|#{session_name}"
	deadline := time.Now().Add(time.Minute)
	placement := broker.Placement{MuxSession: "main", MuxWindowID: new("@1"), MuxPaneID: new("%3")}
	keys, err := ParsePressKeys([]string{"A", ";", "Enter"})
	if err != nil {
		t.Fatal(err)
	}
	verify := tmuxTestBounded(tmuxTestReply("%3|@1|main\n", "display-message", "-p", "-t", "%3", format))
	moved := verify
	moved.out = "%3|@2|main"
	send := tmuxTestBounded(tmuxTestReply("", "send-keys", "-t", "%3", "0x41", "0x3b", "Enter"))
	adapter := tmuxTestAdapter(t, verify, send, moved)
	if err := adapter.CheckKeyTarget("%3", placement, deadline); err != nil {
		t.Fatal(err)
	}
	if err := adapter.SendKeys("%3", keys, deadline); err != nil {
		t.Fatal(err)
	}
	tmuxTestErrorContains(t, adapter.CheckKeyTarget("%3", placement, deadline),
		"press target context does not match the recorded placement")
}

type tmuxTestCall struct {
	argv    []string
	out     string
	err     error
	bounded bool
}

type tmuxTestRunner struct {
	t     *testing.T
	calls []tmuxTestCall
}

func (r *tmuxTestRunner) BinaryExists(name string) bool { return name == "tmux" }

func (r *tmuxTestRunner) Run(argv []string) (string, error) {
	return r.run(argv, false)
}

func (r *tmuxTestRunner) RunFor(argv []string, timeout time.Duration) (string, error) {
	r.t.Helper()
	if timeout <= 0 || timeout > time.Minute {
		r.t.Fatalf("unexpected timeout %s for %q", timeout, argv)
	}
	return r.run(argv, true)
}

func (r *tmuxTestRunner) run(argv []string, bounded bool) (string, error) {
	r.t.Helper()
	if len(r.calls) == 0 {
		r.t.Fatalf("unexpected tmux command %q", argv)
	}
	call := r.calls[0]
	r.calls = r.calls[1:]
	if !slices.Equal(argv, call.argv) || bounded != call.bounded {
		r.t.Fatalf("tmux argv = %q (bounded %t); want %q (bounded %t)", argv, bounded, call.argv, call.bounded)
	}
	return call.out, call.err
}

func tmuxTestAdapter(t *testing.T, calls ...tmuxTestCall) *Tmux {
	t.Helper()
	runner := &tmuxTestRunner{t: t, calls: calls}
	t.Cleanup(func() {
		if len(runner.calls) != 0 {
			t.Errorf("tmux did not run expected command %q", runner.calls[0].argv)
		}
	})
	return NewTmux(runner, tmuxTestSocket)
}

func tmuxTestReply(out string, args ...string) tmuxTestCall {
	return tmuxTestCall{argv: append([]string{"tmux", "-S", tmuxTestSocket}, args...), out: out}
}

func tmuxTestFailure(kind RunFailureKind, detail string, args ...string) tmuxTestCall {
	call := tmuxTestReply("", args...)
	call.err = &RunFailure{Kind: kind, Detail: detail}
	return call
}

func tmuxTestBounded(call tmuxTestCall) tmuxTestCall {
	call.bounded = true
	return call
}

func tmuxTestPaneContext(pane, reply string) tmuxTestCall {
	return tmuxTestReply(reply, "display-message", "-p", "-t", pane, tmuxTestContextFormat)
}

func tmuxTestLayout(window, reply string) tmuxTestCall {
	return tmuxTestReply(reply, "list-panes", "-t", window, "-F", tmuxTestLayoutFormat)
}

func tmuxTestErrorContains(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("error = %v; want %q", err, want)
	}
}

func tmuxTestCleanup(t *testing.T, err error, unknown bool) {
	t.Helper()
	var failure *Error
	if err == nil {
		t.Fatal("pane creation unexpectedly succeeded")
	}
	if !unknown {
		if errors.As(err, &failure) && failure.Cleanup != nil {
			t.Fatalf("refusal carried cleanup evidence: %+v", failure.Cleanup)
		}
		return
	}
	if !errors.As(err, &failure) || failure.Cleanup == nil || failure.Cleanup.Kind != CleanupUnknown {
		t.Fatalf("error = %v; want unconfirmed cleanup", err)
	}
}
