//go:build darwin || linux

package runner

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const handshakeTestStamp = "2027-01-01T00:00:01.000000+00:00"

type handshakeFixture struct {
	conn, creatorConn *sqlite3.Conn
	original          broker.RunRecord
	paths             artifact.Paths
	descriptor        artifact.LaunchDescriptor
	host              *handshakeTestHost
}

func newHandshakeFixture(t *testing.T) handshakeFixture {
	t.Helper()
	// The real runtime layout must fit the short macOS Unix socket limit.
	dir, err := os.MkdirTemp("/tmp", "rh-")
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
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := openHandshakeDB(t, path)
	fleet, err := broker.RegisterFleet(conn, "startup fixture", func(*sqlite3.Conn, int64) (broker.Placement, error) {
		return broker.Placement{Backend: "tmux", MuxSession: "fixture", MuxServer: filepath.Join(root, "mux"),
			MuxWindowID: new("@1"), MuxWindowName: new("main"), MuxPaneID: new("%1"),
			ColumnSide: "left", CodingAgent: "codex"}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	member, director, err := broker.RegisterMemberRows(conn, fleet.FleetID, "worker", "", broker.Placement{
		Backend: "tmux", MuxSession: "fixture", MuxServer: filepath.Join(root, "mux"),
		WindowOrdinal: 1, ColumnSide: "left", CodingAgent: "codex",
	})
	if err != nil {
		t.Fatal(err)
	}
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	storedIdentity, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	paths, err := artifact.ForRun(identity, 1)
	if err != nil {
		t.Fatal(err)
	}
	creator := host.ProcessIdentity{PID: os.Getpid(), StartIdentity: "private-creator-generation"}
	run, err := broker.InsertRun(conn, broker.NewRun{
		MemberID: member.MemberID, FleetID: fleet.FleetID, DirectorMemberID: director,
		Backend: "codex", DatabaseIdentityJSON: string(storedIdentity), LaunchNonce: strings.Repeat("a", 64),
		RuntimePath: paths.RunDir, ResolvedMode: "approve-for-me", NativeVersion: new("0.177.3"),
		OwnerPID: int64(creator.PID), OwnerStartIdentity: creator.StartIdentity,
	})
	if err != nil || run.RunID != 1 {
		t.Fatalf("register private startup run: %+v, %v", run, err)
	}
	allocation, err := artifact.CreateRunArtifacts(conn, run.RunID, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := allocation.Close(); err != nil {
			t.Error(err)
		}
	})
	run = handshakeReadRun(t, conn, run.RunID)
	descriptor, err := artifact.NewLaunchDescriptor(run, artifact.SpawnSpec{
		Argv: []string{filepath.Join(root, "fixture-native"), "--no-daemon", "--approve-for-me", "literal prompt 世界"},
		Cwd:  root, Environment: [][2]string{{"FIXTURE_VALUE", "literal value"}},
		Size: artifact.TerminalSize{Rows: 24, Cols: 80},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := allocation.WriteDescriptor(descriptor); err != nil {
		t.Fatal(err)
	}
	h := &handshakeTestHost{
		origin: time.Now(), creator: creator, runner: host.ProcessIdentity{PID: 401, StartIdentity: "private-runner-generation"},
		child: host.ProcessIdentity{PID: 402, StartIdentity: "private-child-generation"}, wantSpawn: descriptor.Spawn,
	}
	h.creatorAlive.Store(true)
	return handshakeFixture{conn, openHandshakeDB(t, path), run, paths, descriptor, h}
}

func openHandshakeDB(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	return conn
}

func handshakeReadRun(t *testing.T, conn *sqlite3.Conn, id int64) broker.RunRecord {
	t.Helper()
	run, err := broker.GetRun(conn, id)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

type handshakeTestHost struct {
	origin          time.Time
	elapsed         atomic.Int64
	creatorAlive    atomic.Bool
	creator, runner host.ProcessIdentity
	child           host.ProcessIdentity
	wantSpawn       artifact.SpawnSpec
	spawned         atomic.Int32
	spawnDeadline   time.Time
}

func (h *handshakeTestHost) Now() time.Time    { return h.origin.Add(time.Duration(h.elapsed.Load())) }
func (h *handshakeTestHost) WallStamp() string { return handshakeTestStamp }
func (h *handshakeTestHost) RunnerIdentity() (host.ProcessIdentity, error) {
	return h.runner, nil
}
func (h *handshakeTestHost) CreatorMatches(creator host.ProcessIdentity) (bool, error) {
	if creator != h.creator {
		return false, errors.New("startup inspected an unrelated process")
	}
	return h.creatorAlive.Load(), nil
}
func (h *handshakeTestHost) ValidateSpawn(run broker.RunRecord, spawn artifact.SpawnSpec) error {
	if run.ResolvedMode != "approve-for-me" || !reflect.DeepEqual(spawn, h.wantSpawn) {
		return errors.New("startup changed the registered policy or spawn specification")
	}
	return nil
}
func (h *handshakeTestHost) Spawn(spawn artifact.SpawnSpec, deadline time.Time) (host.ProcessIdentity, error) {
	h.spawned.Add(1)
	h.spawnDeadline = deadline
	if !reflect.DeepEqual(spawn, h.wantSpawn) {
		return host.ProcessIdentity{}, errors.New("startup changed the injected native spawn")
	}
	return h.child, nil
}

type handshakeJob struct {
	started control.StartedReply
	err     error
	done    chan struct{}
}

func (f handshakeFixture) start(t *testing.T) *handshakeJob {
	t.Helper()
	server, err := NewHandshake(f.conn, f.paths.Descriptor, f.host)
	if err != nil {
		t.Fatal(err)
	}
	job := &handshakeJob{done: make(chan struct{})}
	ctx, cancel := context.WithTimeout(t.Context(), 8*time.Second)
	go func() {
		defer close(job.done)
		job.started, job.err = server.WaitStart(ctx)
	}()
	t.Cleanup(func() {
		cancel()
		select {
		case <-job.done:
		case <-time.After(time.Second):
			t.Error("startup did not stop after cancellation")
		}
		if err := server.Close(); err != nil {
			t.Error(err)
		}
	})
	return job
}

func (job *handshakeJob) wait(t *testing.T) (control.StartedReply, error) {
	t.Helper()
	select {
	case <-job.done:
		return job.started, job.err
	case <-time.After(4 * time.Second):
		t.Fatal("startup did not finish by the test deadline")
		return control.StartedReply{}, nil
	}
}

func (f handshakeFixture) connect(t *testing.T) *control.Client {
	t.Helper()
	client, err := control.ConnectStarting(f.paths.ControlSocket, time.Now().Add(2*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = client.Close() })
	return client
}

func (f handshakeFixture) prepare(t *testing.T, client *control.Client, remaining uint64) control.PreparedReply {
	t.Helper()
	prepared, err := client.Prepare(f.descriptor.Identity, remaining, time.Now().Add(2*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	if prepared.Runner != f.host.runner || prepared.Identity.OwnerEpoch != f.original.OwnerEpoch+1 ||
		prepared.Identity.RunID != f.original.RunID {
		t.Fatalf("prepared reply has incorrect runner or identity: %+v", prepared)
	}
	if _, err := os.Lstat(f.paths.Descriptor); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("successful prepare did not consume its descriptor: %v", err)
	}
	return prepared
}

func (f handshakeFixture) publish(t *testing.T, prepared control.PreparedReply) {
	t.Helper()
	sql := fmt.Sprintf(`
BEGIN IMMEDIATE;
UPDATE member_placements SET mux_pane_id='%%9', mux_window_id='@2', mux_window_name='worker' WHERE member_id=%d;
UPDATE member_runs SET status='prepared' WHERE run_id=%d AND owner_epoch=%d AND status='starting';
COMMIT;`, f.original.MemberID, f.original.RunID, prepared.Identity.OwnerEpoch)
	if err := f.creatorConn.Exec(sql); err != nil {
		t.Fatal(err)
	}
	if run := handshakeReadRun(t, f.creatorConn, f.original.RunID); run.Status != "prepared" || run.ChildPID != nil {
		t.Fatalf("creator did not publish a prepared run without a child: %+v", run)
	}
}

func TestRunnerHandshakeTransfersOwnershipAndPublishesStartBeforeReply(t *testing.T) {
	f := newHandshakeFixture(t)
	job := f.start(t)
	creator := f.connect(t)
	info, err := os.Lstat(f.paths.ControlSocket)
	if err != nil || info.Mode().Type() != os.ModeSocket || info.Mode().Perm() != 0o600 {
		t.Fatalf("runtime control socket is not private: %v, %v", info, err)
	}
	starting := handshakeReadRun(t, f.creatorConn, f.original.RunID)
	if starting.Status != "starting" || starting.OwnerKind != "runner" || starting.OwnerEpoch != f.original.OwnerEpoch+1 ||
		starting.OwnerPID != int64(f.host.runner.PID) || starting.OwnerStartIdentity != f.host.runner.StartIdentity || starting.ChildPID != nil ||
		starting.RunnerPID == nil || *starting.RunnerPID != int64(f.host.runner.PID) ||
		starting.RunnerStartIdentity == nil || *starting.RunnerStartIdentity != f.host.runner.StartIdentity {
		t.Fatalf("runner ownership transfer did not preserve pending startup: %+v", starting)
	}
	lock, err := artifact.AcquireRunLock(f.creatorConn, starting.Owner())
	if err != nil || lock != nil {
		if lock != nil {
			_ = lock.Close()
		}
		t.Fatalf("startup did not retain its run lock: %v", err)
	}
	for _, invalid := range []uint64{0, 10_001} {
		_, err := creator.Prepare(f.descriptor.Identity, invalid, time.Now().Add(2*time.Second))
		if err == nil || err.Error() != "runner control: invalid handshake budget" {
			t.Fatalf("invalid prepare budget %d: %v", invalid, err)
		}
	}
	if _, err := creator.Prepare(artifact.ControlIdentityFromRun(starting), 2_000, time.Now().Add(2*time.Second)); err == nil ||
		err.Error() != "runner control: control run/database/nonce/epoch identity mismatch" {
		t.Fatalf("prepare accepted the runner's epoch in place of the original creator's: %v", err)
	}
	if _, err := os.Lstat(f.paths.Descriptor); err != nil || f.host.spawned.Load() != 0 {
		t.Fatalf("invalid prepare affected descriptor or child: %v", err)
	}
	prepared := f.prepare(t, creator, 2_000)
	if got := handshakeReadRun(t, f.creatorConn, f.original.RunID); got.Status != "starting" || got.ChildPID != nil {
		t.Fatalf("prepare reply committed state that belongs to its creator: %+v", got)
	}
	f.publish(t, prepared)
	intruder := f.connect(t)
	if _, err := intruder.Start(prepared.Identity, "%9", time.Now().Add(2*time.Second)); err == nil ||
		err.Error() != "runner control: start requires prepared creator connection" || f.host.spawned.Load() != 0 {
		t.Fatalf("another connection started the prepared run: %v", err)
	}

	started, err := creator.Start(prepared.Identity, "%9", time.Now().Add(2*time.Second))
	if err != nil || !started.Identity.Same(prepared.Identity) || started.Runner != f.host.runner || started.Child != f.host.child {
		t.Fatalf("started reply = %+v, %v", started, err)
	}
	run := handshakeReadRun(t, f.creatorConn, f.original.RunID)
	if run.Status != "running" || run.OwnerEpoch != prepared.Identity.OwnerEpoch ||
		run.ChildPID == nil || *run.ChildPID != int64(f.host.child.PID) || run.ChildStartIdentity == nil ||
		*run.ChildStartIdentity != f.host.child.StartIdentity || run.StartedAt == nil || *run.StartedAt != handshakeTestStamp {
		t.Fatalf("started reply preceded durable child publication: %+v", run)
	}
	result, err := job.wait(t)
	if err != nil || !result.Identity.Same(started.Identity) || result.Runner != started.Runner || result.Child != started.Child {
		t.Fatalf("startup did not hand off the acknowledged runner and child: %+v, %v", result, err)
	}
	if calls := f.host.spawned.Load(); calls != 1 || !f.host.spawnDeadline.Equal(f.host.origin.Add(2*time.Second)) {
		t.Fatalf("spawn calls=%d, deadline offset=%v", calls, f.host.spawnDeadline.Sub(f.host.origin))
	}
}

func TestRunnerHandshakeRejectsStaleCreatorBeforeOwnershipTransfer(t *testing.T) {
	f := newHandshakeFixture(t)
	f.host.creatorAlive.Store(false)
	server, err := NewHandshake(f.conn, f.paths.Descriptor, f.host)
	if server != nil {
		_ = server.Close()
	}
	if err == nil || err.Error() != "launch creator process identity changed" {
		t.Fatalf("startup with stale creator = %v", err)
	}
	if got := handshakeReadRun(t, f.creatorConn, f.original.RunID); !reflect.DeepEqual(got, f.original) {
		t.Fatalf("stale creator changed the stored run: %+v", got)
	}
	if _, err := os.Lstat(f.paths.ControlSocket); !errors.Is(err, os.ErrNotExist) || f.host.spawned.Load() != 0 {
		t.Fatalf("stale creator published a socket or spawned a child: %v", err)
	}
	if _, err := os.Lstat(f.paths.Descriptor); err != nil {
		t.Fatalf("stale creator removed the allocated descriptor: %v", err)
	}
}

func TestRunnerHandshakeFencesNativeSpawnAfterPrepare(t *testing.T) {
	for _, tc := range []struct{ name, cause string }{
		{"expired budget", "operation exceeded its deadline"},
		{"creator generation changed", "creator disconnected before native start"},
		{"prepared connection disconnected", "creator control disconnected before start"},
		{"wrong pane", "start placement changed"},
		{"unpublished prepared status", "start requires published prepared state"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newHandshakeFixture(t)
			job := f.start(t)
			creator := f.connect(t)
			prepared := f.prepare(t, creator, 2_000)
			if tc.name != "unpublished prepared status" {
				f.publish(t, prepared)
			}
			pane := "%9"
			switch tc.name {
			case "expired budget":
				f.host.elapsed.Store(int64(2 * time.Second))
			case "creator generation changed":
				f.host.creatorAlive.Store(false)
			case "prepared connection disconnected":
				if err := creator.Close(); err != nil {
					t.Fatal(err)
				}
			case "wrong pane":
				pane = "%77"
			}
			if tc.name != "prepared connection disconnected" {
				if _, err := creator.Start(prepared.Identity, pane, time.Now().Add(2*time.Second)); err == nil {
					t.Fatal("startup acknowledged an invalid start")
				}
			}
			if _, err := job.wait(t); err == nil || !strings.Contains(err.Error(), tc.cause) {
				t.Fatalf("startup failure = %v; want %q", err, tc.cause)
			}
			run := handshakeReadRun(t, f.creatorConn, f.original.RunID)
			if run.Status == "running" || run.ChildPID != nil || run.ChildStartIdentity != nil || f.host.spawned.Load() != 0 {
				t.Fatalf("rejected start reached the native spawner or published a child: %+v", run)
			}
		})
	}
}
