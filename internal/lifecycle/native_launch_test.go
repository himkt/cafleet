package lifecycle

import (
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
)

const nativeLaunchTestSocket = "/private/tmux socket"

func TestNativeLaunchHostSplitsWithOriginalArgumentsAndRetainsCleanupEvidence(t *testing.T) {
	target := mux.NewWindowTarget{Session: "main", WindowName: "new member window"}
	argv := []string{"/absolute/cafleet", "--database-url", "sqlite:////tmp/private db", "__member-run", "--descriptor", "/tmp/private launch.json"}
	newWindow := append([]string{"new-window", "-d", "-t", "main:", "-n", "new member window", "-c", "/private/working dir", "-P", "-F", "#{window_id}|#{pane_id}"}, argv...)
	t.Run("prepared pane", func(t *testing.T) {
		runner := nativeLaunchTestRunnerFor(t,
			nativeLaunchCall("@4|%9", newWindow...),
			nativeLaunchContext("%9", "main|@4|%9"),
			nativeLaunchCall("", "select-pane", "-t", "%9", "-T", "2 - worker"),
		)
		adapter := nativeLaunchTestHost(t, runner, target)
		pane, err := adapter.SplitRunner("2 - worker", argv, time.Now().Add(2*time.Second))
		if err != nil || pane != (mux.SpawnedPane{WindowID: "@4", PaneID: "%9"}) {
			t.Fatalf("split = %+v, %v; want spawned pane %%9 in @4", pane, err)
		}
	})
	t.Run("lost response", func(t *testing.T) {
		call := nativeLaunchCall("", newWindow...)
		call.err = &mux.RunFailure{Kind: mux.RunFailed, Detail: "lost server"}
		adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t, call), target)
		_, err := adapter.SplitRunner("2 - worker", argv, time.Now().Add(2*time.Second))
		var failure *mux.Error
		if !errors.As(err, &failure) || !strings.HasPrefix(err.Error(), "runner pane spawn failed: ") ||
			failure.Cleanup == nil || failure.Cleanup.Kind != mux.CleanupUnknown {
			t.Fatalf("split error = %v; want runner prefix and unconfirmed pane cleanup", err)
		}
	})
}

func TestNativeLaunchHostClosesOnlyOwnedPaneAndRevalidatesRestoreAnchor(t *testing.T) {
	pane := mux.SpawnedPane{WindowID: "@4", PaneID: "%9"}
	target := mux.ColumnTarget{Session: "main", WindowID: "@4", ManagedPanes: []string{"%1", "%2"}}
	t.Run("close then restore an owned window", func(t *testing.T) {
		runner := nativeLaunchTestRunnerFor(t,
			nativeLaunchContext("%9", "main|@4|%9"),
			nativeLaunchCall("", "kill-pane", "-t", "%9"),
			nativeLaunchContext("%1", "main|@4|%1"),
			nativeLaunchCall("%1|0|0|100|20|41\n%2|0|21|100|20|41\n", "list-panes", "-t", "@4", "-F",
				"#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"),
			nativeLaunchCall("", "select-layout", "-E", "-t", "%1"),
		)
		adapter := nativeLaunchTestHost(t, runner, target)
		if err := adapter.ClosePane(pane, time.Now().Add(2*time.Second)); err != nil {
			t.Fatal(err)
		}
		if err := adapter.RestoreLayoutAfterClose(pane, time.Now().Add(2*time.Second)); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("missing pane is already closed", func(t *testing.T) {
		adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t, nativeLaunchContext("%9", "||")), target)
		if err := adapter.ClosePane(pane, time.Now().Add(2*time.Second)); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("moved pane is preserved", func(t *testing.T) {
		adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t, nativeLaunchContext("%9", "main|@5|%9")), target)
		err := adapter.ClosePane(pane, time.Now().Add(2*time.Second))
		const want = "runner pane cleanup failed: pane %9 has changed placement in window @4"
		if err == nil || err.Error() != want {
			t.Fatalf("close error = %v; want %q", err, want)
		}
	})
	t.Run("moved restore anchor is preserved", func(t *testing.T) {
		adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t, nativeLaunchContext("%1", "foreign|@4|%1")), target)
		err := adapter.RestoreLayoutAfterClose(pane, time.Now().Add(2*time.Second))
		const want = "pane %1 is missing or has changed placement in window @4"
		if err == nil || err.Error() != want {
			t.Fatalf("restore error = %v; want %q", err, want)
		}
	})
}

type nativeLaunchMuxCall struct {
	argv []string
	out  string
	err  error
}

type nativeLaunchRunner struct {
	t     *testing.T
	calls []nativeLaunchMuxCall
}

func (r *nativeLaunchRunner) BinaryExists(name string) bool { return name == "tmux" }

func (r *nativeLaunchRunner) Run(argv []string) (string, error) {
	r.t.Fatalf("native launch ran an unbounded mux command: %q", argv)
	return "", errors.New("unexpected unbounded mux command")
}

func (r *nativeLaunchRunner) RunFor(argv []string, budget time.Duration) (string, error) {
	r.t.Helper()
	if len(r.calls) == 0 {
		r.t.Fatalf("unexpected mux command %q", argv)
	}
	call := r.calls[0]
	r.calls = r.calls[1:]
	if !slices.Equal(argv, call.argv) || budget <= 0 || budget > 2*time.Second {
		r.t.Fatalf("mux command %q within %v; want %q and remaining deadline budget", argv, budget, call.argv)
	}
	return call.out, call.err
}

func nativeLaunchTestRunnerFor(t *testing.T, calls ...nativeLaunchMuxCall) *nativeLaunchRunner {
	t.Helper()
	runner := &nativeLaunchRunner{t: t, calls: calls}
	t.Cleanup(func() {
		if len(runner.calls) != 0 {
			t.Errorf("missing mux command %q", runner.calls[0].argv)
		}
	})
	return runner
}

func nativeLaunchCall(output string, argv ...string) nativeLaunchMuxCall {
	return nativeLaunchMuxCall{out: output, argv: append([]string{"tmux", "-S", nativeLaunchTestSocket}, argv...)}
}

func nativeLaunchContext(pane, reply string) nativeLaunchMuxCall {
	return nativeLaunchCall(reply, "display-message", "-p", "-t", pane, "#{session_name}|#{window_id}|#{pane_id}")
}

func nativeLaunchServer() mux.CallerServer {
	return mux.CallerServer{Backend: "tmux", Name: nativeLaunchTestSocket}
}

func nativeLaunchTestHost(t *testing.T, runner mux.CommandRunner, target mux.PaneTarget) *NativeLaunchHost {
	t.Helper()
	unexpected := func(identity host.ProcessIdentity) error {
		t.Fatalf("unexpected native process operation for %+v", identity)
		return errors.New("unexpected native process operation")
	}
	adapter := newNativeLaunchHostWithProcess(nativeLaunchServer(), runner, target, "/private/working dir",
		func(identity host.ProcessIdentity) (bool, error) { return false, unexpected(identity) }, unexpected)
	nativeLaunchCleanupHost(t, adapter)
	return adapter
}

func nativeLaunchCleanupHost(t *testing.T, adapter *NativeLaunchHost) {
	t.Helper()
	t.Cleanup(func() {
		if err := adapter.Close(); err != nil {
			t.Error(err)
		}
	})
}
