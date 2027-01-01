package runner

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"golang.org/x/sys/unix"
)

func TestRunningControlIsolatesBadRequestsAndRepliesAfterOwnedShutdown(t *testing.T) {
	fixture := newRunningControlFixture(t)
	shutdownEntered := make(chan time.Time, 1)
	allowShutdown := make(chan struct{})
	defer func() {
		select {
		case <-allowShutdown:
		default:
			close(allowShutdown)
		}
	}()
	fixture.host.shutdown = func(deadline time.Time) (control.ShutdownReply, error) {
		shutdownEntered <- deadline
		select {
		case <-allowShutdown:
		case <-time.After(2 * time.Second):
			return control.ShutdownReply{}, errors.New("fixture did not release shutdown")
		}
		return control.ShutdownReply{NativeExit: &control.LifecycleExit{Kind: "Code", Value: 7}, CleanupState: "complete", Diagnostics: []string{}}, nil
	}
	done := fixture.serve(t)
	bad := fixture.dial(t)
	good := fixture.dial(t)
	stale := fixture.identity
	stale.OwnerEpoch++
	for _, tc := range []struct{ body, want string }{
		{fixture.lifecycleBody(t, "shutdown", stale), "control run/database/nonce/epoch identity mismatch"},
		{fixture.lifecycleBody(t, "health", stale), "control run/database/nonce/epoch identity mismatch"},
		{strings.Replace(fixture.lifecycleBody(t, "health", fixture.identity), `"protocol_version":3`, `"protocol_version":3.0`, 1), "control frame requires integer protocol_version 3"},
		{strings.Replace(fixture.lifecycleBody(t, "health", fixture.identity), `"run_id":7`, `"run_id":7,"run_id":7`, 1), "malformed or duplicate control JSON fields"},
	} {
		runningControlWrite(t, bad, runningControlWire(tc.body))
		assertRunningControlError(t, runningControlRead(t, bad), tc.want)
	}
	staleInput := fixture.inputRequest(t, "stale-owner", 30*time.Second)
	staleInput.Identity = stale
	staleWire, err := control.EncodeInputRequest(staleInput)
	if err != nil {
		t.Fatal(err)
	}
	runningControlWrite(t, bad, staleWire)
	assertRunningControlError(t, runningControlRead(t, bad), "control run/database/nonce/epoch identity mismatch")
	if fixture.host.healthCalls.Load() != 0 || fixture.host.shutdownCalls.Load() != 0 || fixture.host.inputCalls.Load() != 0 {
		t.Fatal("rejected frames reached the running host")
	}
	oversize := fixture.dial(t)
	runningControlWrite(t, oversize, binary.BigEndian.AppendUint32(nil, 65537))
	assertRunningControlClosed(t, oversize)
	fixture.assertHealthy(t, good)
	fixture.assertHealthy(t, bad)

	start := time.Now()
	runningControlWrite(t, good, runningControlWire(fixture.lifecycleBody(t, "shutdown", fixture.identity)))
	select {
	case deadline := <-shutdownEntered:
		wantBudget := 4 * fixture.host.ShutdownUnit()
		if deadline.Before(start.Add(wantBudget)) || deadline.After(time.Now().Add(wantBudget)) {
			t.Fatalf("shutdown cleanup deadline %v does not use the original %v budget", deadline, wantBudget)
		}
	case <-time.After(time.Second):
		t.Fatal("valid shutdown did not enter owned cleanup")
	}
	if err := good.SetReadDeadline(time.Now().Add(35 * time.Millisecond)); err != nil {
		t.Fatal(err)
	}
	var probe [1]byte
	if count, err := good.Read(probe[:]); count != 0 || !errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("shutdown replied before cleanup: read %d, error %v", count, err)
	}
	close(allowShutdown)
	const want = `{"protocol_version":3,"result":{"native_exit":{"Code":7},"cleanup_state":"complete","diagnostics":[]}}`
	if reply := runningControlRead(t, good); string(reply) != want {
		t.Fatalf("shutdown reply = %s, want %s", reply, want)
	}
	select {
	case err := <-done:
		if err != nil || fixture.host.shutdownCalls.Load() != 1 {
			t.Fatalf("shutdown service exit = %v, cleanup calls %d", err, fixture.host.shutdownCalls.Load())
		}
	case <-time.After(time.Second):
		t.Fatal("running service did not stop after shutdown")
	}
}

func TestRunningShutdownEncodesIncompleteCleanup(t *testing.T) {
	for _, tc := range []struct {
		exit *control.LifecycleExit
		want string
	}{
		{&control.LifecycleExit{Kind: "Signal", Value: 9}, `{"Signal":9}`},
		{nil, "null"},
	} {
		frame, err := encodeRunningShutdown(control.ShutdownReply{
			NativeExit: tc.exit, CleanupState: "incomplete", Diagnostics: []string{"first", "second"},
		}, nil)
		want := `{"protocol_version":3,"result":{"native_exit":` + tc.want + `,"cleanup_state":"incomplete","diagnostics":["first","second"]}}`
		if err != nil || !bytes.Equal(frame, runningControlWire(want)) {
			t.Fatalf("shutdown frame = %q, %v, want framed %s", frame, err, want)
		}
	}
}

func TestRunningControlCapsBlockedShutdownReplyAtOriginalStorageDeadline(t *testing.T) {
	fixture := newRunningControlFixture(t)
	slow, inherited := fixture.connectedPair(t)
	limitRunningControlSendBuffer(t, inherited.conn)
	entered := make(chan time.Time, 1)
	fixture.host.shutdown = func(deadline time.Time) (control.ShutdownReply, error) {
		entered <- deadline
		return control.ShutdownReply{CleanupState: "incomplete", Diagnostics: []string{strings.Repeat("x", 48*1024)}}, nil
	}
	done := fixture.serve(t, inherited)
	runningControlWrite(t, slow, runningControlWire(fixture.lifecycleBody(t, "shutdown", fixture.identity)))
	var deadline time.Time
	select {
	case deadline = <-entered:
	case <-time.After(time.Second):
		t.Fatal("shutdown cleanup did not start")
	}
	select {
	case <-done:
		if delta := time.Since(deadline); delta < -30*time.Millisecond || delta > 500*time.Millisecond {
			t.Fatalf("shutdown exited %v from its original storage deadline while output was blocked", delta)
		}
	case <-time.After(time.Until(deadline.Add(500 * time.Millisecond))):
		t.Fatal("unread shutdown reply kept the running service alive beyond its storage deadline")
	}
}

func TestRunningControlBoundsInputBeforeHandlerAdmission(t *testing.T) {
	fixture := newRunningControlFixture(t)
	observed := make(chan runningControlInput, 3)
	fixture.host.input = func(request control.InputRequest, deadline time.Time) (control.InputReply, error) {
		observed <- runningControlInput{request: request, deadline: deadline, at: time.Now()}
		return control.InputReply{Submission: &control.InputSubmission{Status: "rejected", Stage: "zero_bytes", Reason: new("fixture refusal")}}, nil
	}
	fixture.serve(t)
	peer := fixture.dial(t)
	for _, tc := range []struct {
		name    string
		expiry  time.Duration
		minLeft time.Duration
		maxLeft time.Duration
	}{
		{"expired", -time.Millisecond, 0, 0},
		{"short wire deadline", time.Second, 300 * time.Millisecond, time.Second},
		{"admission cap", 30 * time.Second, 4 * time.Second, 5 * time.Second},
	} {
		t.Run(tc.name, func(t *testing.T) {
			request := fixture.inputRequest(t, tc.name, tc.expiry)
			frame, err := control.EncodeInputRequest(request)
			if err != nil {
				t.Fatal(err)
			}
			runningControlWrite(t, peer, frame[:2])
			runningControlWrite(t, peer, frame[2:])
			body := runningControlRead(t, peer)
			if tc.expiry < 0 {
				assertRunningControlError(t, body, "operation exceeded its deadline")
				select {
				case call := <-observed:
					t.Fatalf("expired input reached the handler: %+v", call)
				default:
				}
				return
			}
			reply, err := control.DecodeInputReply(body, request)
			if err != nil || reply.Submission == nil || reply.Submission.Status != "rejected" {
				t.Fatalf("input reply = %+v, %v", reply, err)
			}
			select {
			case call := <-observed:
				remaining := call.deadline.Sub(call.at)
				if remaining < tc.minLeft || remaining > tc.maxLeft || call.request.OperationKey != request.OperationKey ||
					call.request.Literal != request.Literal || call.request.ExpiresAtMonoNS != request.ExpiresAtMonoNS {
					t.Fatalf("handler received %+v with %v left, want request %+v and budget [%v, %v]", call.request, remaining, request, tc.minLeft, tc.maxLeft)
				}
			default:
				t.Fatal("input reply has no handler dispatch")
			}
		})
	}
}

func TestRunningControlPreservesHandshakePeerBuffersAndAdmissionTime(t *testing.T) {
	fixture := newRunningControlFixture(t)
	client, inherited := fixture.connectedPair(t)
	entered := make(chan time.Time, 1)
	fixture.host.input = func(_ control.InputRequest, deadline time.Time) (control.InputReply, error) {
		entered <- deadline
		return control.InputReply{Submission: &control.InputSubmission{Status: "rejected", Stage: "zero_bytes", Reason: new("fixture refusal")}}, nil
	}
	const priorBody = `{"protocol_version":3,"result":{"phase":"handshake"}}`
	prior := runningControlWire(priorBody)
	runningControlWrite(t, inherited.conn, prior[:3])
	inherited.pending = prior[3:]

	request := fixture.inputRequest(t, "buffered input", 30*time.Second)
	input, err := control.EncodeInputRequest(request)
	if err != nil {
		t.Fatal(err)
	}
	health := runningControlWire(fixture.lifecycleBody(t, "health", fixture.identity))
	admitted := time.Now().Add(-200 * time.Millisecond)
	frames, err := inherited.decoder.Feed(append(health, input[:2]...), admitted)
	if err != nil || len(frames) != 1 {
		t.Fatalf("simulated handshake buffered frames = %v, %v; want health and a partial input header", frames, err)
	}
	inherited.frames = frames
	fixture.serve(t, inherited)
	runningControlWrite(t, client, input[2:])

	if got := runningControlRead(t, client); string(got) != priorBody {
		t.Fatalf("old pending handshake reply = %q, want %q", got, priorBody)
	}
	fixture.assertHealthBody(t, runningControlRead(t, client))
	if got, err := control.DecodeInputReply(runningControlRead(t, client), request); err != nil || got.Submission == nil {
		t.Fatalf("reconstructed input reply = %+v, %v", got, err)
	}
	select {
	case deadline := <-entered:
		if want := admitted.Add(5 * time.Second); !deadline.Equal(want) {
			t.Fatalf("handoff input deadline = %v, want %v from the existing header", deadline, want)
		}
	default:
		t.Fatal("handoff input did not reach the handler")
	}
}

func TestRunningControlFlushesPendingRepliesInOrderWithoutBlockingAnotherPeer(t *testing.T) {
	fixture := newRunningControlFixture(t)
	slow, inherited := fixture.connectedPair(t)
	limitRunningControlSendBuffer(t, inherited.conn)
	const payloadBytes = 48 * 1024
	detail := strings.Repeat("x", payloadBytes)
	slowDispatched := make(chan struct{}, 1)
	fixture.host.input = func(control.InputRequest, time.Time) (control.InputReply, error) {
		slowDispatched <- struct{}{}
		return control.InputReply{}, errors.New(detail)
	}
	fixture.serve(t, inherited)
	input, err := control.EncodeInputRequest(fixture.inputRequest(t, "slow", 30*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	health := runningControlWire(fixture.lifecycleBody(t, "health", fixture.identity))
	runningControlWrite(t, slow, append(input, health...))
	select {
	case <-slowDispatched:
	case <-time.After(time.Second):
		t.Fatal("slow peer did not reach the handler")
	}

	fast := fixture.dial(t)
	fixture.assertHealthy(t, fast)
	assertRunningControlError(t, runningControlRead(t, slow), detail)
	fixture.assertHealthBody(t, runningControlRead(t, slow))
	if fixture.host.inputCalls.Load() != 1 || fixture.host.healthCalls.Load() != 2 {
		t.Fatalf("unexpected dispatch counts: input %d, health %d", fixture.host.inputCalls.Load(), fixture.host.healthCalls.Load())
	}
}

func TestRunningControlDropsOverLimitPeersAndContinuesServing(t *testing.T) {
	t.Run("open peers cap", func(t *testing.T) {
		fixture := newRunningControlFixture(t)
		var clients []*net.UnixConn
		var inherited []*handshakePeer
		for range 32 {
			client, server := fixture.connectedPair(t)
			clients = append(clients, client)
			inherited = append(inherited, server)
		}
		fixture.serve(t, inherited...)
		extra := fixture.dial(t)
		assertRunningControlClosed(t, extra)
		fixture.assertHealthy(t, clients[0])
	})
	t.Run("too many frames in one receive batch", func(t *testing.T) {
		fixture := newRunningControlFixture(t)
		flood, inherited := fixture.connectedPair(t)
		runningControlWrite(t, flood, bytes.Repeat(runningControlWire(`{}`), 17))
		fixture.serve(t, inherited)
		assertRunningControlClosed(t, flood)
		fixture.assertHealthy(t, fixture.dial(t))
	})
	t.Run("pending reply cap", func(t *testing.T) {
		fixture := newRunningControlFixture(t)
		flood, inherited := fixture.connectedPair(t)
		limitRunningControlSendBuffer(t, inherited.conn)
		fixture.host.input = func(control.InputRequest, time.Time) (control.InputReply, error) {
			return control.InputReply{}, errors.New(strings.Repeat("x", 48*1024))
		}
		request, err := control.EncodeInputRequest(fixture.inputRequest(t, "flood", 30*time.Second))
		if err != nil {
			t.Fatal(err)
		}
		runningControlWrite(t, flood, bytes.Repeat(request, 3))
		fixture.serve(t, inherited)
		fixture.assertHealthy(t, fixture.dial(t))
		if err := waitRunningControlUnreadClose(flood, time.Now().Add(time.Second)); err != nil {
			t.Fatalf("over-limit peer did not close while its replies were unread: %v", err)
		}
		if err := flood.SetReadDeadline(time.Now().Add(time.Second)); err != nil {
			t.Fatal(err)
		}
		partial, err := io.ReadAll(flood)
		if (err != nil && !errors.Is(err, syscall.ECONNRESET)) || len(partial) >= 48*1024 {
			t.Fatalf("over-limit peer read %d bytes, error %v; want its pending reply discarded on close", len(partial), err)
		}
		if calls := fixture.host.inputCalls.Load(); calls != 2 {
			t.Fatalf("over-limit peer reached input handler %d times, want the first two requests only", calls)
		}
	})
}

type runningControlInput struct {
	request      control.InputRequest
	deadline, at time.Time
}

type runningControlTestHost struct {
	snapshot                               control.HealthSnapshot
	input                                  func(control.InputRequest, time.Time) (control.InputReply, error)
	shutdown                               func(time.Time) (control.ShutdownReply, error)
	healthCalls, inputCalls, shutdownCalls atomic.Int32
	deadline                               time.Time
}

func (*runningControlTestHost) Now() time.Time                { return time.Now() }
func (*runningControlTestHost) Sample() (clock.Sample, error) { return clock.Now() }
func (*runningControlTestHost) ShutdownUnit() time.Duration   { return 250 * time.Millisecond }

func (fixture *runningControlTestHost) Health() (control.HealthSnapshot, error) {
	fixture.healthCalls.Add(1)
	return fixture.snapshot, nil
}

func (fixture *runningControlTestHost) HandleInput(request control.InputRequest, deadline time.Time) (control.InputReply, error) {
	fixture.inputCalls.Add(1)
	if fixture.input == nil {
		return control.InputReply{}, errors.New("fixture input handler was unexpectedly called")
	}
	return fixture.input(request, deadline)
}

func (fixture *runningControlTestHost) Shutdown(deadline time.Time) (control.ShutdownReply, error) {
	fixture.shutdownCalls.Add(1)
	if fixture.shutdown == nil {
		return control.ShutdownReply{}, errors.New("fixture shutdown was unexpectedly called")
	}
	return fixture.shutdown(deadline)
}

type runningControlFixture struct {
	listener *net.UnixListener
	identity artifact.ControlIdentity
	run      broker.RunRecord
	host     *runningControlTestHost
}

func newRunningControlFixture(t *testing.T) runningControlFixture {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "cfrun-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	path := filepath.Join(dir, "control.sock")
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	const raw = `{"canonical_path":"/private/fixture.db","instance_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","device":1,"inode":2}`
	database, err := storage.DecodeIdentity(raw)
	if err != nil {
		t.Fatal(err)
	}
	runner := runningControlLiveProcess(t, os.Getpid())
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	native := exec.CommandContext(ctx, "/bin/cat")
	stdin, err := native.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := native.Start(); err != nil {
		stdin.Close()
		t.Fatal(err)
	}
	t.Cleanup(func() {
		stdin.Close()
		if err := native.Wait(); err != nil {
			t.Errorf("reap private health child: %v", err)
		}
	})
	child := runningControlLiveProcess(t, native.Process.Pid)
	run := broker.RunRecord{FleetID: 2, MemberID: 3, DirectorMemberID: 1, RunID: 7, OwnerEpoch: 2,
		DatabaseIdentity: database, DatabaseIdentityJSON: raw, LaunchNonce: strings.Repeat("c", 64),
		OwnerPID: int64(runner.PID), OwnerStartIdentity: runner.StartIdentity, RunnerPID: new(int64(runner.PID)), RunnerStartIdentity: &runner.StartIdentity,
		ChildPID: new(int64(child.PID)), ChildStartIdentity: &child.StartIdentity}
	identity := artifact.ControlIdentityFromRun(run)
	return runningControlFixture{listener: listener, identity: identity, run: run, host: &runningControlTestHost{
		snapshot: control.HealthSnapshot{Identity: identity, Runner: runner, Child: &child, OutputSeq: 1<<54 + 1},
	}}
}

func runningControlLiveProcess(t *testing.T, pid int) host.ProcessIdentity {
	t.Helper()
	process, err := host.InspectProcess(pid)
	if err != nil || process == nil || process.Zombie {
		t.Fatalf("inspect live fixture PID %d: %+v, %v", pid, process, err)
	}
	return process.Identity
}

func (fixture runningControlFixture) serve(t *testing.T, inherited ...*handshakePeer) <-chan error {
	t.Helper()
	ctx, cancel := context.WithCancel(t.Context())
	done := make(chan error, 1)
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		pump := newRunningControlPump(fixture.listener, inherited, fixture.identity)
		done <- fixture.host.serve(ctx, pump)
	}()
	t.Cleanup(func() {
		cancel()
		fixture.listener.Close()
		for _, peer := range inherited {
			peer.conn.Close()
		}
		select {
		case <-stopped:
		case <-time.After(3 * time.Second):
			t.Error("private running service did not stop")
		}
	})
	return done
}

func (fixture runningControlFixture) dial(t *testing.T) *net.UnixConn {
	t.Helper()
	conn, err := net.DialUnix("unix", nil, fixture.listener.Addr().(*net.UnixAddr))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	return conn
}

func (fixture runningControlFixture) connectedPair(t *testing.T) (*net.UnixConn, *handshakePeer) {
	t.Helper()
	client := fixture.dial(t)
	server, err := fixture.listener.AcceptUnix()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { server.Close() })
	return client, &handshakePeer{conn: server}
}

func (fixture runningControlFixture) assertHealthy(t *testing.T, peer *net.UnixConn) {
	t.Helper()
	runningControlWrite(t, peer, runningControlWire(fixture.lifecycleBody(t, "health", fixture.identity)))
	fixture.assertHealthBody(t, runningControlRead(t, peer))
}

func (fixture runningControlFixture) assertHealthBody(t *testing.T, body []byte) {
	t.Helper()
	got, err := control.DecodeHealth(body, fixture.run)
	want := fixture.host.snapshot
	if err != nil || !got.Identity.Same(want.Identity) || got.Runner != want.Runner || got.Child == nil || *got.Child != *want.Child ||
		got.OutputSeq != want.OutputSeq || got.Observation != nil || got.MessageDelivery != nil {
		t.Fatalf("health response = %+v, %v; want %+v", got, err, want)
	}
}

func (fixture runningControlFixture) inputRequest(t *testing.T, key string, remaining time.Duration) control.InputRequest {
	t.Helper()
	sample, err := clock.Now()
	if err != nil {
		t.Fatal(err)
	}
	return control.InputRequest{Kind: "submit_prompt", Identity: fixture.identity, OperationKey: key, Literal: "private fixture text",
		ExpiresAtMonoNS: uint64(int64(sample.MonotonicNS) + int64(remaining))}
}

func (fixture runningControlFixture) lifecycleBody(t *testing.T, kind string, identity artifact.ControlIdentity) string {
	t.Helper()
	raw, err := json.Marshal(identity)
	if err != nil {
		t.Fatal(err)
	}
	return `{"kind":"` + kind + `","protocol_version":3,"identity":` + string(raw) + `}`
}

func runningControlWire(body string) []byte {
	return append(binary.BigEndian.AppendUint32(nil, uint32(len(body))), body...)
}

func runningControlWrite(t *testing.T, peer *net.UnixConn, wire []byte) {
	t.Helper()
	if err := peer.SetWriteDeadline(time.Now().Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	if written, err := peer.Write(wire); err != nil || written != len(wire) {
		t.Fatalf("wrote %d/%d control frame bytes: %v", written, len(wire), err)
	}
}

func runningControlRead(t *testing.T, peer *net.UnixConn) []byte {
	t.Helper()
	if err := peer.SetReadDeadline(time.Now().Add(2 * time.Second)); err != nil {
		t.Fatal(err)
	}
	var header [4]byte
	if _, err := io.ReadFull(peer, header[:]); err != nil {
		t.Fatal(err)
	}
	length := binary.BigEndian.Uint32(header[:])
	if length > 65536 {
		t.Fatalf("reply exceeds the protocol cap: %d bytes", length)
	}
	body := make([]byte, length)
	if _, err := io.ReadFull(peer, body); err != nil {
		t.Fatal(err)
	}
	return body
}

func assertRunningControlError(t *testing.T, body []byte, want string) {
	t.Helper()
	fields, err := control.DecodeBody(body)
	var message string
	if err != nil || len(fields) != 2 || json.Unmarshal(fields["error"], &message) != nil || message != want {
		t.Fatalf("control error = %q (parse error %v, frame %d bytes), want %q", abbreviateRunningControl(message), err, len(body), abbreviateRunningControl(want))
	}
}

func abbreviateRunningControl(text string) string {
	if len(text) > 120 {
		return text[:120] + "…"
	}
	return text
}

func assertRunningControlClosed(t *testing.T, peer *net.UnixConn) {
	t.Helper()
	if err := peer.SetReadDeadline(time.Now().Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	var byteRead [1]byte
	if n, err := peer.Read(byteRead[:]); n != 0 || (!errors.Is(err, io.EOF) && !errors.Is(err, syscall.ECONNRESET)) {
		t.Fatalf("over-limit peer read %d bytes, error %v, want connection closed", n, err)
	}
}

func limitRunningControlSendBuffer(t *testing.T, peer *net.UnixConn) {
	t.Helper()
	if err := peer.SetWriteBuffer(1024); err != nil {
		t.Fatal(err)
	}
	raw, err := peer.SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var size int
	var socketErr error
	if err := raw.Control(func(fd uintptr) {
		size, socketErr = unix.GetsockoptInt(int(fd), unix.SOL_SOCKET, unix.SO_SNDBUF)
	}); err != nil || socketErr != nil || size <= 0 || size >= 48*1024 {
		t.Fatalf("native send buffer = %d, errors %v, %v; want real backpressure below one reply", size, err, socketErr)
	}
}

func (host *runningControlTestHost) ReceiveInput(_ uint64, request control.InputRequest, deadline time.Time) (*control.InputReply, error) {
	reply, err := host.HandleInput(request, deadline)
	return &reply, err
}

func (host *runningControlTestHost) RequestShutdown(_ uint64, _ time.Time) error {
	host.deadline = host.Now().Add(4 * host.ShutdownUnit())
	return nil
}

func (host *runningControlTestHost) serve(ctx context.Context, pump *runningControlPump) (err error) {
	defer func() { err = errors.Join(err, pump.Close()) }()
	for {
		if err := pump.Poll(ctx, host); err != nil {
			return err
		}
		if pump.shutdownPeer != nil {
			reply, cause := host.Shutdown(host.deadline)
			return errors.Join(cause, pump.ReplyShutdown(ctx, reply, cause, host.deadline))
		}
		if err := waitRunningPoll(ctx, runningPollInterval); err != nil {
			return err
		}
	}
}
