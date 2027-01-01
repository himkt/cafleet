package lifecycle

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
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

func TestNativeLaunchHostWaitsForPrivateListenerAndStartsOnPreparedStream(t *testing.T) {
	_, descriptor, paths := nativeLaunchFixture(t)
	listener := nativeLaunchListen(t, paths.ControlSocket, 0644)
	adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t), mux.NewWindowTarget{Session: "main"})
	preparedIdentity := descriptor.Identity
	preparedIdentity.OwnerEpoch++
	runner := host.ProcessIdentity{PID: 401, StartIdentity: "runner-start"}
	child := host.ProcessIdentity{PID: 402, StartIdentity: "child-start"}
	peer := nativeLaunchPeer(listener, true, func(conn *net.UnixConn) error {
		prepare, err := nativeLaunchRead(conn, "prepare", descriptor.Identity)
		if err != nil {
			return err
		}
		if prepare.RemainingMS == nil || *prepare.RemainingMS != 10000 {
			return fmt.Errorf("prepare remaining_ms = %v; want capped 10000", prepare.RemainingMS)
		}
		if err := nativeLaunchReply(conn, nativeLaunchPreparedWire{
			Identity: preparedIdentity, Runner: nativeLaunchProcessWireOf(runner),
		}); err != nil {
			return err
		}
		start, err := nativeLaunchRead(conn, "start", preparedIdentity)
		if err != nil {
			return err
		}
		if start.PaneID == nil || *start.PaneID != "%9" {
			return fmt.Errorf("start pane_id = %v; want %%9", start.PaneID)
		}
		return nativeLaunchReply(conn, nativeLaunchStartedWire{
			Identity: preparedIdentity, Runner: nativeLaunchProcessWireOf(runner), Child: nativeLaunchProcessWireOf(child),
		})
	})
	deadline := time.Now().Add(15 * time.Second)
	prepared, err := adapter.WaitPrepared(descriptor, deadline)
	if err != nil || prepared.Runner != runner || !nativeLaunchSameIdentity(prepared.Identity, preparedIdentity) {
		t.Fatalf("prepare = %+v, %v; want runner %+v and prepared epoch", prepared, err, runner)
	}
	started, err := adapter.Start(prepared, broker.Placement{MuxPaneID: new("%9")}, deadline)
	if err != nil || started.Runner != runner || started.Child != child || !nativeLaunchSameIdentity(started.Identity, preparedIdentity) {
		t.Fatalf("start = %+v, %v; want runner %+v, child %+v and prepared epoch", started, err, runner, child)
	}
	nativeLaunchAwaitPeer(t, peer)
}

func TestNativeLaunchHostRejectsAliasedSocketAndDoesNotReplayPrepare(t *testing.T) {
	t.Run("socket symlink", func(t *testing.T) {
		_, descriptor, paths := nativeLaunchFixture(t)
		listener := nativeLaunchListen(t, filepath.Join(paths.RunDir, "foreign.sock"), 0600)
		if err := os.Symlink(listener.Addr().String(), paths.ControlSocket); err != nil {
			t.Fatal(err)
		}
		adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t), mux.NewWindowTarget{Session: "main"})
		_, err := adapter.WaitPrepared(descriptor, time.Now().Add(2*time.Second))
		if err == nil || err.Error() != "private control socket identity required" {
			t.Fatalf("aliased socket error = %v; want private identity refusal", err)
		}
		if err := nativeLaunchNoConnection(listener); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("prepare written before peer disconnect", func(t *testing.T) {
		_, descriptor, paths := nativeLaunchFixture(t)
		listener := nativeLaunchListen(t, paths.ControlSocket, 0600)
		adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t), mux.NewWindowTarget{Session: "main"})
		peer := nativeLaunchPeer(listener, false, func(conn *net.UnixConn) error {
			req, err := nativeLaunchRead(conn, "prepare", descriptor.Identity)
			if err != nil {
				return err
			}
			if req.RemainingMS == nil || *req.RemainingMS == 0 || *req.RemainingMS > 2000 {
				return fmt.Errorf("prepare remaining_ms = %v; want positive remaining time in the original 2 s budget", req.RemainingMS)
			}
			return nil
		})
		deadline := time.Now().Add(2 * time.Second)
		_, err := adapter.WaitPrepared(descriptor, deadline)
		if err == nil || err.Error() != "control endpoint disconnected before reply" {
			t.Fatalf("lost prepare reply error = %v; want a terminal disconnect", err)
		}
		nativeLaunchAwaitPeer(t, peer)
		_, err = adapter.Start(Prepared{Identity: descriptor.Identity}, broker.Placement{MuxPaneID: new("%9")}, deadline)
		if err == nil || err.Error() != "prepared control connection required" {
			t.Fatalf("start after lost preparation = %v; want no retained connection", err)
		}
		if err := nativeLaunchNoConnection(listener); err != nil {
			t.Fatal(err)
		}
	})
}

func TestNativeLaunchHostShutdownUsesReadyControlWithoutSignaling(t *testing.T) {
	run, _, paths := nativeLaunchFixture(t)
	listener := nativeLaunchListen(t, paths.ControlSocket, 0600)
	peer := nativeLaunchPeer(listener, false, func(conn *net.UnixConn) error {
		if _, err := nativeLaunchRead(conn, "shutdown", artifact.ControlIdentityFromRun(run)); err != nil {
			return err
		}
		return nativeLaunchReply(conn, struct {
			NativeExit   map[string]int32 `json:"native_exit"`
			CleanupState string           `json:"cleanup_state"`
			Diagnostics  []string         `json:"diagnostics"`
		}{NativeExit: map[string]int32{"Code": 7}, CleanupState: "complete", Diagnostics: []string{}})
	})
	adapter := nativeLaunchTestHost(t, nativeLaunchTestRunnerFor(t), mux.NewWindowTarget{Session: "main"})
	outcome, err := adapter.ShutdownOwned(run, NewShutdownDeadlines(time.Now(), time.Second))
	if err != nil || outcome.NativeExit == nil || *outcome.NativeExit != (ChildExit{Kind: ChildExitCode, Value: 7}) ||
		outcome.CleanupState != "complete" || len(outcome.Diagnostics) != 0 {
		t.Fatalf("shutdown = %+v, %v; want confirmed exit 7 and complete cleanup", outcome, err)
	}
	nativeLaunchAwaitPeer(t, peer)
}

func TestNativeLaunchHostShutdownFallbackSignalsOnlyMatchingGeneration(t *testing.T) {
	const reconcile = "runner control shutdown unavailable; descendant cleanup requires explicit reconciliation"
	for _, tc := range []struct {
		name                      string
		match, confirmTermination bool
		wantSignals               int
		notes                     []string
	}{
		{"recorded generation absent", false, false, 0, []string{reconcile}},
		{"matching generation terminates", true, true, 1, []string{reconcile}},
		{"matching generation persists", true, false, 1, []string{reconcile, "owned runner termination remains unconfirmed"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			run, _, _ := nativeLaunchFixture(t)
			signals := 0
			wantOwner := host.ProcessIdentity{PID: int(run.OwnerPID), StartIdentity: run.OwnerStartIdentity}
			matches := func(identity host.ProcessIdentity) (bool, error) {
				if identity != wantOwner {
					t.Fatalf("runner identity checked = %+v; want %+v", identity, wantOwner)
				}
				return tc.match && !(tc.confirmTermination && signals != 0), nil
			}
			terminate := func(identity host.ProcessIdentity) error {
				if identity != wantOwner || !tc.match {
					t.Fatalf("attempted to signal generation %+v; expected live generation %+v, live = %t", identity, wantOwner, tc.match)
				}
				signals++
				return nil
			}
			adapter := newNativeLaunchHostWithProcess(nativeLaunchServer(), nativeLaunchTestRunnerFor(t),
				mux.NewWindowTarget{Session: "main"}, "/private/working dir", matches, terminate)
			nativeLaunchCleanupHost(t, adapter)
			start := time.Now()
			outcome, err := adapter.ShutdownOwned(run, NewShutdownDeadlines(start, 25*time.Millisecond))
			if err != nil || outcome.NativeExit != nil || outcome.CleanupState != "incomplete" ||
				!slices.Equal(outcome.Diagnostics, tc.notes) || signals != tc.wantSignals || time.Since(start) > 2*time.Second {
				t.Fatalf("fallback = %+v, %v in %s after %d signals; want bounded incomplete cleanup, notes %q and %d signals",
					outcome, err, time.Since(start), signals, tc.notes, tc.wantSignals)
			}
		})
	}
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

func nativeLaunchFixture(t *testing.T) (broker.RunRecord, artifact.LaunchDescriptor, artifact.Paths) {
	t.Helper()
	conn, path, member, settings := pendingFixture(t)
	deadline := time.Now().Add(5 * time.Second)
	pending, err := RegisterPendingRun(conn, member, settings, deadline)
	if err != nil || pending == nil {
		t.Fatalf("register private native fixture: %+v, %v", pending, err)
	}
	artifacts, err := artifact.CreateRunArtifacts(conn, pending.Run.RunID, deadline)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := artifacts.Close(); err != nil {
			t.Error(err)
		}
	})
	run := pending.Run
	run.OwnerKind, run.OwnerEpoch, run.OwnerPID, run.OwnerStartIdentity = "runner", 2, 401, "runner-start"
	descriptor, err := artifact.NewLaunchDescriptor(pending.Run, artifact.SpawnSpec{
		Argv: []string{"codex", "private fixture"}, Cwd: filepath.Dir(path), Size: artifact.TerminalSize{Rows: 24, Cols: 80},
	})
	if err != nil {
		t.Fatal(err)
	}
	return run, descriptor, artifacts.Paths
}

func nativeLaunchListen(t *testing.T, path string, mode os.FileMode) *net.UnixListener {
	t.Helper()
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	if err := os.Chmod(path, mode); err != nil {
		t.Fatal(err)
	}
	return listener
}

func nativeLaunchPeer(listener *net.UnixListener, waitPrivate bool, work func(*net.UnixConn) error) <-chan error {
	done := make(chan error, 1)
	go func() {
		done <- func() error {
			if waitPrivate {
				if err := nativeLaunchNoConnection(listener); err != nil {
					return err
				}
				if err := os.Chmod(listener.Addr().String(), 0600); err != nil {
					return err
				}
			}
			deadline := time.Now().Add(4 * time.Second)
			if err := listener.SetDeadline(deadline); err != nil {
				return err
			}
			conn, err := listener.AcceptUnix()
			if err != nil {
				return err
			}
			defer conn.Close()
			if err := conn.SetDeadline(deadline); err != nil {
				return err
			}
			return work(conn)
		}()
	}()
	return done
}

func nativeLaunchNoConnection(listener *net.UnixListener) error {
	if err := listener.SetDeadline(time.Now().Add(75 * time.Millisecond)); err != nil {
		return err
	}
	conn, err := listener.AcceptUnix()
	if err == nil {
		conn.Close()
		return errors.New("unexpected connection to the private test listener")
	}
	var timeout net.Error
	if !errors.As(err, &timeout) || !timeout.Timeout() {
		return err
	}
	return nil
}

func nativeLaunchAwaitPeer(t *testing.T, peer <-chan error) {
	t.Helper()
	select {
	case err := <-peer:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("private control peer did not finish within its watchdog")
	}
}

func nativeLaunchRead(conn *net.UnixConn, kind string, identity artifact.ControlIdentity) (control.LifecycleRequest, error) {
	var header [4]byte
	if _, err := io.ReadFull(conn, header[:]); err != nil {
		return control.LifecycleRequest{}, err
	}
	length := binary.BigEndian.Uint32(header[:])
	if length == 0 || length > 65_536 {
		return control.LifecycleRequest{}, fmt.Errorf("invalid request frame size: %d", length)
	}
	body := make([]byte, length)
	if _, err := io.ReadFull(conn, body); err != nil {
		return control.LifecycleRequest{}, err
	}
	req, err := control.DecodeLifecycleRequest(body)
	if err != nil {
		return req, err
	}
	if req.Kind != kind || !nativeLaunchSameIdentity(req.Identity, identity) {
		return req, fmt.Errorf("unexpected request kind or identity: %s; want %s with %+v", body, kind, identity)
	}
	return req, nil
}

func nativeLaunchSameIdentity(a, b artifact.ControlIdentity) bool {
	left, leftErr := storage.DecodeIdentity(string(a.DatabaseIdentityJSON))
	right, rightErr := storage.DecodeIdentity(string(b.DatabaseIdentityJSON))
	return a.RunID == b.RunID && a.FleetID == b.FleetID && a.MemberID == b.MemberID &&
		a.DirectorMemberID == b.DirectorMemberID && a.OwnerEpoch == b.OwnerEpoch && a.LaunchNonce == b.LaunchNonce &&
		leftErr == nil && rightErr == nil && left.Same(right)
}

func nativeLaunchReply(conn *net.UnixConn, value any) error {
	body, err := json.Marshal(struct {
		ProtocolVersion int `json:"protocol_version"`
		Result          any `json:"result"`
	}{ProtocolVersion: 3, Result: value})
	if err != nil {
		return err
	}
	frame, err := control.EncodeFrame(body)
	if err != nil {
		return err
	}
	_, err = io.Copy(conn, bytes.NewReader(frame))
	return err
}

type nativeLaunchProcessWire struct {
	PID           int    `json:"pid"`
	StartIdentity string `json:"start_identity"`
}

func nativeLaunchProcessWireOf(identity host.ProcessIdentity) nativeLaunchProcessWire {
	return nativeLaunchProcessWire{PID: identity.PID, StartIdentity: identity.StartIdentity}
}

type nativeLaunchPreparedWire struct {
	Identity artifact.ControlIdentity `json:"identity"`
	Runner   nativeLaunchProcessWire  `json:"runner"`
}

type nativeLaunchStartedWire struct {
	Identity artifact.ControlIdentity `json:"identity"`
	Runner   nativeLaunchProcessWire  `json:"runner"`
	Child    nativeLaunchProcessWire  `json:"child"`
}
