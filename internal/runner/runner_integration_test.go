//go:build darwin || linux

package runner

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"reflect"
	"strings"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

const (
	runnerIntegrationReady = "full-ready\r\n"
	runnerIntegrationInput = "manual ;$\n"
	runnerIntegrationEcho  = "manual ;$\r\nnative:manual ;$\r\n"
	runnerIntegrationTail  = "full-final\r\n"
	runnerIntegrationCode  = 7
)

func TestMemberRunnerCarriesStartupConnectionThroughTransportAndShutdown(t *testing.T) {
	creatorProcess := runnerIntegrationCreator(t)
	f := newRunnerIntegrationFixture(t, creatorProcess)
	outer := runnerShutdownAttach(t)
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	var validated atomic.Int32
	var code int
	var runErr error
	done := make(chan struct{})
	go func() {
		defer close(done)
		code, runErr = runMemberWith(ctx, f.runner, f.paths.Descriptor, outer.terminal, func(run broker.RunRecord, spawn artifact.SpawnSpec) error {
			validated.Add(1)
			if run.RunID != f.run.RunID || run.ResolvedMode != "approve-for-me" || !reflect.DeepEqual(spawn, f.descriptor.Spawn) {
				return errors.New("runner changed the selected policy or private spawn descriptor")
			}
			return nil
		})
	}()
	t.Cleanup(func() {
		cancel()
		select {
		case <-done:
		case <-time.After(runnerProcessTestBudget):
			t.Error("private runner did not stop after cancellation")
		}
	})

	deadline := func() time.Time { return time.Now().Add(runnerProcessTestBudget) }
	creator, err := control.ConnectStarting(f.paths.ControlSocket, deadline())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { creator.Close() })
	prepared, err := creator.Prepare(f.descriptor.Identity, 8_000, deadline())
	if err != nil {
		t.Fatal(err)
	}
	transferred := handshakeReadRun(t, f.creator, f.run.RunID)
	if prepared.Runner.PID != os.Getpid() || prepared.Runner == creatorProcess ||
		prepared.Identity.OwnerEpoch != f.run.OwnerEpoch+1 || !prepared.Identity.Same(artifact.ControlIdentityFromRun(transferred)) ||
		transferred.Status != "starting" || transferred.ChildPID != nil {
		t.Fatalf("prepare reply=%+v durable startup=%+v", prepared, transferred)
	}
	if _, err := os.Lstat(f.paths.Descriptor); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("descriptor was not consumed at prepare: %v", err)
	}
	f.publishPrepared(t, prepared.Identity.OwnerEpoch)
	started, err := creator.Start(prepared.Identity, "%9", deadline())
	if err != nil {
		t.Fatal(err)
	}
	running := handshakeReadRun(t, f.creator, f.run.RunID)
	if !started.Identity.Same(prepared.Identity) || started.Runner != prepared.Runner || started.Child.PID <= 0 ||
		running.Status != "running" || running.ChildPID == nil || *running.ChildPID != int64(started.Child.PID) ||
		running.ChildStartIdentity == nil || *running.ChildStartIdentity != started.Child.StartIdentity {
		t.Fatalf("start acknowledged without publishing native generation: reply=%+v durable=%+v", started, running)
	}
	if validated.Load() == 0 {
		t.Fatal("integrated startup bypassed the registered spawn validator")
	}
	runnerShutdownExpectBytes(t, outer.masterFD, runnerIntegrationReady)
	if n, err := unix.Write(outer.masterFD, []byte(runnerIntegrationInput)); err != nil || n != len(runnerIntegrationInput) {
		t.Fatalf("drive private outer PTY: wrote %d, error=%v", n, err)
	}
	runnerShutdownExpectBytes(t, outer.masterFD, runnerIntegrationEcho)

	stale, err := creator.Exchange(runnerIntegrationHealthRequest(t, f.descriptor.Identity), deadline())
	if err != nil {
		t.Fatal(err)
	}
	var rejected struct{ Error string }
	if err := json.Unmarshal(stale.Body, &rejected); err != nil || rejected.Error != "control run/database/nonce/epoch identity mismatch" {
		t.Fatalf("old creator identity remained valid on inherited stream: %s, %v", stale.Body, err)
	}
	response, err := creator.Exchange(runnerIntegrationHealthRequest(t, started.Identity), deadline())
	if err != nil {
		t.Fatal(err)
	}
	health, err := control.DecodeHealth(response.Body, running)
	if err != nil || health.Runner != started.Runner || health.Child == nil || *health.Child != started.Child ||
		health.OutputSeq < uint64(len(runnerIntegrationReady)+len(runnerIntegrationEcho)) {
		t.Fatalf("inherited control stream health=%+v error=%v", health, err)
	}

	reply, err := creator.Shutdown(started.Identity, deadline())
	if err != nil || reply.NativeExit == nil || reply.NativeExit.Kind != "Code" || reply.NativeExit.Value != runnerIntegrationCode ||
		reply.CleanupState != "complete" || len(reply.Diagnostics) != 0 {
		t.Fatalf("live shutdown reply=%+v error=%v", reply, err)
	}
	runnerShutdownExpectBytes(t, outer.masterFD, runnerIntegrationTail)
	select {
	case <-done:
	case <-time.After(runnerProcessTestBudget):
		t.Fatal("runner did not return after replying to shutdown")
	}
	if code != runnerIntegrationCode || runErr != nil {
		t.Fatalf("runner status=%d error=%v, want native code %d", code, runErr, runnerIntegrationCode)
	}
	runnerProcessTestReaped(t, started.Child.PID)
	outer.assertRestored(t)
	finished := handshakeReadRun(t, f.creator, f.run.RunID)
	if finished.Status != "exited" || finished.CleanupState != "complete" || finished.ExitCode == nil || *finished.ExitCode != runnerIntegrationCode ||
		finished.EndedAt == nil || finished.OwnerEpoch != started.Identity.OwnerEpoch {
		t.Fatalf("runner returned before final durable state: %+v", finished)
	}
	runnerIntegrationAssertExitEvent(t, f.creator, f.run.RunID)
	if _, err := os.Lstat(f.paths.ControlSocket); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("private control endpoint remains after runner exit: %v", err)
	}
	lock, err := artifact.AcquireRunLock(f.creator, finished.Owner())
	if err != nil || lock == nil {
		t.Fatalf("runner did not release its run lock: %v", err)
	}
	if err := lock.Close(); err != nil {
		t.Fatal(err)
	}
}

type runnerIntegrationFixture struct {
	runner, creator *sqlite3.Conn
	run             broker.RunRecord
	paths           artifact.Paths
	descriptor      artifact.LaunchDescriptor
}

func newRunnerIntegrationFixture(t *testing.T, creator host.ProcessIdentity) runnerIntegrationFixture {
	t.Helper()
	// Keep derived control paths under the shorter native Unix sockaddr limit.
	dir, err := os.MkdirTemp("/tmp", "ri-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	root, err := filepath.EvalSymlinks(dir)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(root, "runner.db")
	conn := openHandshakeDB(t, path)
	if err := storage.Initialize(conn); err != nil {
		t.Fatal(err)
	}
	fleet, err := broker.RegisterFleet(conn, "integrated runner", func(*sqlite3.Conn, int64) (broker.Placement, error) {
		return broker.Placement{Backend: "tmux", MuxSession: "fixture", MuxServer: filepath.Join(root, "unused-mux"),
			MuxWindowID: new("@1"), MuxWindowName: new("main"), MuxPaneID: new("%1"),
			ColumnSide: "left", CodingAgent: "codex"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	member, director, err := broker.RegisterMemberRows(conn, fleet.FleetID, "worker", "", broker.Placement{
		Backend: "tmux", MuxSession: "fixture", MuxServer: filepath.Join(root, "unused-mux"),
		WindowOrdinal: 1, ColumnSide: "left", CodingAgent: "codex",
	})
	if err != nil {
		t.Fatal(err)
	}
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	stored, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	paths, err := artifact.ForRun(identity, 1)
	if err != nil {
		t.Fatal(err)
	}
	run, err := broker.InsertRun(conn, broker.NewRun{
		MemberID: member.MemberID, FleetID: fleet.FleetID, DirectorMemberID: director,
		Backend: "codex", DatabaseIdentityJSON: string(stored), LaunchNonce: strings.Repeat("a", 64),
		RuntimePath: paths.RunDir, ResolvedMode: "approve-for-me", NativeVersion: new("0.177.3"),
		OwnerPID: int64(creator.PID), OwnerStartIdentity: creator.StartIdentity,
	})
	if err != nil || run.RunID != 1 {
		t.Fatalf("register integrated run: %+v, %v", run, err)
	}
	allocation, err := artifact.CreateRunArtifacts(conn, run.RunID, time.Now().Add(runnerProcessTestBudget))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := allocation.Close(); err != nil {
			t.Error(err)
		}
	})
	run = handshakeReadRun(t, conn, run.RunID)
	spec := runnerProcessTestSpec(t, "integrated")
	spec.Argv = []string{spec.Argv[0], "-test.run=^TestMemberRunnerIntegrationPrivateChild$", "--", "native"}
	spec.Cwd = root
	descriptor, err := artifact.NewLaunchDescriptor(run, spec)
	if err != nil {
		t.Fatal(err)
	}
	if err := allocation.WriteDescriptor(descriptor); err != nil {
		t.Fatal(err)
	}
	return runnerIntegrationFixture{runner: openHandshakeDB(t, path), creator: conn, run: run, paths: paths, descriptor: descriptor}
}

func (f runnerIntegrationFixture) publishPrepared(t *testing.T, epoch int64) {
	t.Helper()
	if err := f.creator.Exec(fmt.Sprintf(`BEGIN IMMEDIATE;
		UPDATE member_placements SET mux_pane_id='%%9',mux_window_id='@2',mux_window_name='worker' WHERE member_id=%d;
		UPDATE member_runs SET status='prepared' WHERE run_id=%d AND owner_epoch=%d AND status='starting'; COMMIT;`, f.run.MemberID, f.run.RunID, epoch)); err != nil {
		t.Fatal(err)
	}
}

func runnerIntegrationCreator(t *testing.T) host.ProcessIdentity {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(exe, "-test.run=^TestMemberRunnerIntegrationPrivateChild$", "--", "creator")
	cmd.Dir, cmd.Env = t.TempDir(), []string{}
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		stdin.Close()
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() { done <- cmd.Wait() }()
	t.Cleanup(func() {
		stdin.Close()
		select {
		case err := <-done:
			if err != nil {
				t.Error(err)
			}
		case <-time.After(runnerProcessTestBudget):
			if err := cmd.Process.Kill(); err != nil && !errors.Is(err, os.ErrProcessDone) {
				t.Error(err)
			}
			t.Error("private creator did not exit after pipe close")
			select {
			case <-done:
			case <-time.After(runnerProcessTestBudget):
				t.Error("private creator was not reaped after cleanup")
			}
		}
	})
	return runnerProcessTestInspect(t, cmd.Process.Pid).Identity
}

func runnerIntegrationHealthRequest(t *testing.T, identity artifact.ControlIdentity) []byte {
	t.Helper()
	body, err := json.Marshal(struct {
		Kind            string                   `json:"kind"`
		ProtocolVersion uint32                   `json:"protocol_version"`
		Identity        artifact.ControlIdentity `json:"identity"`
	}{Kind: "health", ProtocolVersion: 3, Identity: identity})
	if err != nil {
		t.Fatal(err)
	}
	return body
}

func runnerIntegrationAssertExitEvent(t *testing.T, conn *sqlite3.Conn, runID int64) {
	t.Helper()
	stmt, _, err := conn.Prepare(`SELECT json_extract(payload_json,'$.cause.kind'),json_extract(payload_json,'$.cause.exit_code')
		FROM member_runtime_events WHERE run_id=?1 AND kind='runner_exited'`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.BindInt64(1, runID); err != nil {
		t.Fatal(err)
	}
	if !stmt.Step() || stmt.ColumnText(0) != "native_exit" || stmt.ColumnInt64(1) != runnerIntegrationCode || stmt.Step() || stmt.Err() != nil {
		t.Fatalf("runner did not persist exactly one native exit event: %v", stmt.Err())
	}
}

func TestMemberRunnerIntegrationPrivateChild(t *testing.T) {
	if len(os.Args) < 4 || os.Args[len(os.Args)-2] != "--" {
		return
	}
	watchdog := time.AfterFunc(4*runnerProcessTestBudget, func() { os.Exit(93) })
	defer watchdog.Stop()
	switch os.Args[len(os.Args)-1] {
	case "creator":
		if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
			t.Fatal(err)
		}
	case "native":
		termination := make(chan os.Signal, 1)
		signal.Notify(termination, syscall.SIGTERM)
		defer signal.Stop(termination)
		fmt.Fprintln(os.Stdout, "full-ready")
		line, err := bufio.NewReader(os.Stdin).ReadString('\n')
		if err != nil || line != runnerIntegrationInput {
			t.Fatalf("native received %q, error=%v", line, err)
		}
		fmt.Fprint(os.Stdout, "native:"+line)
		select {
		case <-termination:
			fmt.Fprintln(os.Stderr, "full-final")
			os.Exit(runnerIntegrationCode)
		case <-time.After(3 * runnerProcessTestBudget):
			t.Fatal("private native did not receive shutdown TERM")
		}
	default:
		t.Fatal("unknown integrated runner fixture mode")
	}
}
