//go:build darwin || linux

package runner

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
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
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/himkt/cafleet/internal/terminal"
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

func TestMemberRunnerInputAdmissionAndReplyLoss(t *testing.T) {
	f := newRunnerIntegrationFixtureForNative(t, runnerIntegrationCreator(t), "input")
	outer := runnerShutdownAttach(t)
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	type result struct {
		code int
		err  error
	}
	done := make(chan struct{})
	var outcome result
	go func() {
		defer close(done)
		outcome.code, outcome.err = runMemberWith(ctx, f.runner, f.paths.Descriptor, outer.terminal,
			func(broker.RunRecord, artifact.SpawnSpec) error { return nil })
	}()
	t.Cleanup(func() {
		cancel()
		select {
		case <-done:
		case <-time.After(runnerProcessTestBudget):
			t.Error("private input runner did not stop after cancellation")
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
	f.publishPrepared(t, prepared.Identity.OwnerEpoch)
	started, err := creator.Start(prepared.Identity, "%9", deadline())
	if err != nil {
		t.Fatal(err)
	}
	size, err := outer.terminal.Size()
	if err != nil {
		t.Fatal(err)
	}
	emptyPaint := runnerIntegrationComposer(size, "")
	runnerShutdownExpectBytes(t, outer.masterFD, emptyPaint)
	running := handshakeReadRun(t, f.creator, f.run.RunID)
	frame, err := creator.Exchange(runnerIntegrationHealthRequest(t, started.Identity), deadline())
	if err != nil {
		t.Fatal(err)
	}
	health, err := control.DecodeHealth(frame.Body, running)
	if err != nil || health.OutputSeq != uint64(len(emptyPaint)) {
		t.Fatalf("empty editor observation: health = %+v, error = %v", health, err)
	}

	expired := control.InputRequest{Kind: "submit_prompt", Identity: started.Identity, ExpiresAtMonoNS: 1,
		OperationKey: "prompt:expired-integration", Literal: "expired input must stay off the PTY"}
	_, err = runnerIntegrationInputReply(t, f.paths.ControlSocket, expired)
	if err == nil || err.Error() != "runner control: operation exceeded its deadline" {
		t.Fatalf("expired submission error = %v", err)
	}
	if count := runnerIntegrationCountInputRows(t, f.creator, f.run.RunID); count != 0 {
		t.Fatalf("expired submission created %d receipt rows", count)
	}

	request := control.InputRequest{Kind: "submit_prompt", Identity: started.Identity,
		OperationKey: "prompt:integration-lost-reply", Literal: runnerIntegrationLiteral}
	request = runnerIntegrationInputBudget(t, request, runnerProcessTestBudget)
	lost := runnerIntegrationDialInput(t, f.paths.ControlSocket)
	// Keep the write half open so the pump can finish an admitted request while the reply path is gone.
	if err := lost.CloseRead(); err != nil {
		t.Fatal(err)
	}
	runnerIntegrationWriteInput(t, lost, request)
	var lostReply [1]byte
	if n, err := lost.Read(lostReply[:]); n != 0 || !errors.Is(err, io.EOF) {
		t.Fatalf("closed reply path read error = %v, want EOF", err)
	}
	runnerShutdownExpectBytes(t, outer.masterFD, runnerIntegrationComposer(size, runnerIntegrationLiteral))
	runnerShutdownExpectBytes(t, outer.masterFD, emptyPaint)

	stored := runnerIntegrationWaitForAcceptedInput(t, f, request.OperationKey)
	digest, err := broker.InputPayloadDigest(f.run.RunID, "prompt", runnerIntegrationLiteral)
	if err != nil || stored.Kind != "prompt" || stored.PayloadDigest != digest || stored.DeferredAt != nil || stored.StopCause != nil {
		t.Fatalf("accepted receipt = %+v, digest error = %v", stored, err)
	}
	request = runnerIntegrationInputBudget(t, request, runnerProcessTestBudget)
	readback, err := runnerIntegrationInputReply(t, f.paths.ControlSocket, request)
	if err != nil || readback.Submission == nil || readback.Submission.InputID == nil ||
		*readback.Submission.InputID != stored.InputID || readback.Submission.Status != "accepted" || readback.Submission.Stage != "submitted" {
		t.Fatalf("same-key retry = %+v, error = %v, want accepted receipt %d", readback.Submission, err, stored.InputID)
	}
	if n, err := unix.Write(outer.masterFD, []byte(runnerIntegrationInputBarrier)); err != nil || n != len(runnerIntegrationInputBarrier) {
		t.Fatalf("drive input barrier: wrote %d, error = %v", n, err)
	}
	runnerShutdownExpectBytes(t, outer.masterFD, runnerIntegrationBarrierAck)
	if count := runnerIntegrationCountInputRows(t, f.creator, f.run.RunID); count != 1 {
		t.Fatalf("lost submission reply and retry left %d receipt rows, want 1", count)
	}
	after, err := broker.FindInput(f.creator, f.run.RunID, request.OperationKey)
	if err != nil || !reflect.DeepEqual(after, stored) {
		t.Fatalf("retry changed receipt: before = %+v, after = %+v, error = %v", stored, after, err)
	}
	deferred := runnerIntegrationDeferredSubmission(t, f, started.Identity, outer.masterFD, size)
	resultEvent := runnerIntegrationSubmittedEvent(t, f, deferred)
	if _, err := creator.Shutdown(started.Identity, deadline()); err != nil {
		t.Fatal(err)
	}
	select {
	case <-done:
	case <-time.After(runnerProcessTestBudget):
		t.Fatal("private input runner did not return after shutdown")
	}
	if outcome.code != runnerIntegrationCode || outcome.err != nil {
		t.Fatalf("private input runner exited with status %d, error = %v", outcome.code, outcome.err)
	}
	if event := runnerIntegrationSubmittedEvent(t, f, deferred); event != resultEvent {
		t.Fatalf("shutdown changed the first delivery result event from %d to %d", resultEvent, event)
	}
}

func runnerIntegrationDeferredSubmission(t *testing.T, f runnerIntegrationFixture, identity artifact.ControlIdentity, masterFD int, size terminal.Size) broker.InputOperation {
	t.Helper()
	runnerShutdownExpectBytes(t, masterFD, runnerIntegrationComposer(size, runnerIntegrationOccupied))
	request := control.InputRequest{Kind: "submit_prompt", Identity: identity,
		OperationKey: "prompt:integration-deferred", Literal: runnerIntegrationDeferredLiteral}
	queued, err := runnerIntegrationInputReply(t, f.paths.ControlSocket, runnerIntegrationInputBudget(t, request, runnerProcessTestBudget))
	if err != nil || queued.Submission == nil || queued.Submission.InputID == nil ||
		queued.Submission.Status != "queued" || queued.Submission.Stage != "zero_bytes" ||
		queued.Submission.Reason == nil || *queued.Submission.Reason != "composer_unavailable" {
		t.Fatalf("occupied composer submission = %+v, error = %v", queued.Submission, err)
	}
	inputID := *queued.Submission.InputID
	ready, err := broker.GetInput(f.creator, inputID)
	if err != nil || ready.State != "ready" || ready.DeferredAt == nil || ready.DeferReason == nil ||
		*ready.DeferReason != "composer_unavailable" || ready.DeliveryMethod != nil {
		t.Fatalf("deferred queue receipt = %+v, error = %v", ready, err)
	}
	if n, err := unix.Write(masterFD, []byte(runnerIntegrationClearDraft)); err != nil || n != len(runnerIntegrationClearDraft) {
		t.Fatalf("release the private editor: wrote %d, error = %v", n, err)
	}
	emptyPaint := runnerIntegrationComposer(size, "")
	runnerShutdownExpectBytes(t, masterFD, emptyPaint)
	runnerShutdownExpectBytes(t, masterFD, runnerIntegrationComposer(size, runnerIntegrationDeferredLiteral))
	runnerShutdownExpectBytes(t, masterFD, emptyPaint)
	accepted := runnerIntegrationWaitForAcceptedInput(t, f, request.OperationKey)
	if accepted.InputID != inputID || !reflect.DeepEqual(accepted.DeferredAt, ready.DeferredAt) ||
		!reflect.DeepEqual(accepted.DeferReason, ready.DeferReason) || accepted.DeliveryMethod == nil || *accepted.DeliveryMethod != "profile" {
		t.Fatalf("accepted deferred receipt = %+v; queued receipt = %+v", accepted, ready)
	}
	const evidence = "fixture: operator found no downstream submission"
	reconcile := control.InputRequest{Kind: "receipt", Action: "reconcile", Identity: identity, InputID: inputID,
		ExpectedState: "accepted", Disposition: "not_submitted", EvidenceRef: evidence}
	settled, err := runnerIntegrationInputReply(t, f.paths.ControlSocket, runnerIntegrationInputBudget(t, reconcile, runnerProcessTestBudget))
	if err != nil || settled.Receipt == nil || settled.Receipt.Status != "settled" || settled.Receipt.InputID == nil || *settled.Receipt.InputID != inputID {
		t.Errorf("reconcile accepted deferred input %d: receipt = %+v, error = %v", inputID, settled.Receipt, err)
		runnerIntegrationSubmittedEvent(t, f, *accepted)
		t.FailNow()
	}
	receipt, err := broker.GetInput(f.creator, inputID)
	if err != nil || receipt.State != "settled" || receipt.Disposition == nil || *receipt.Disposition != "not_submitted" ||
		receipt.EvidenceRef == nil || *receipt.EvidenceRef != evidence || !reflect.DeepEqual(receipt.DeferredAt, ready.DeferredAt) {
		t.Fatalf("durable reconciliation = %+v, error = %v", receipt, err)
	}
	return receipt
}

func runnerIntegrationSubmittedEvent(t *testing.T, f runnerIntegrationFixture, receipt broker.InputOperation) int64 {
	t.Helper()
	stmt, _, err := f.creator.Prepare(`SELECT event_id, payload_json FROM member_runtime_events
		WHERE run_id = ?1 AND kind = 'input_delivery_result'`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.BindInt64(1, f.run.RunID); err != nil {
		t.Fatal(err)
	}
	if !stmt.Step() {
		t.Fatalf("run %d has no delivery result for deferred input %d: %v", f.run.RunID, receipt.InputID, stmt.Err())
	}
	eventID, raw := stmt.ColumnInt64(0), stmt.ColumnText(1)
	var payload struct {
		InputID  int64                     `json:"input_id"`
		Stage    string                    `json:"stage"`
		Delivery broker.DeliveryProjection `json:"delivery"`
	}
	if err := json.Unmarshal([]byte(raw), &payload); err != nil || payload.InputID != receipt.InputID ||
		payload.Stage != "submitted" || payload.Delivery.Status != "submitted" ||
		!reflect.DeepEqual(payload.Delivery.Method, receipt.DeliveryMethod) || payload.Delivery.Reason != nil {
		t.Fatalf("delivery result for deferred input %d = %s, error = %v", receipt.InputID, raw, err)
	}
	if stmt.Step() || stmt.Err() != nil {
		t.Fatalf("run %d must have exactly one submitted result, for deferred input %d: %v", f.run.RunID, receipt.InputID, stmt.Err())
	}
	return eventID
}

func runnerIntegrationInputBudget(t *testing.T, request control.InputRequest, remaining time.Duration) control.InputRequest {
	t.Helper()
	sample, err := clock.Now()
	if err != nil {
		t.Fatal(err)
	}
	request.ExpiresAtMonoNS, err = clock.Capture(time.Now().Add(remaining), sample)
	if err != nil {
		t.Fatal(err)
	}
	return request
}

func runnerIntegrationDialInput(t *testing.T, path string) *net.UnixConn {
	t.Helper()
	deadline := time.Now().Add(runnerProcessTestBudget)
	dialer := net.Dialer{Deadline: deadline}
	conn, err := dialer.Dial("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	if err := conn.SetWriteDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	return conn.(*net.UnixConn)
}

func runnerIntegrationWriteInput(t *testing.T, conn *net.UnixConn, request control.InputRequest) {
	t.Helper()
	frame, err := control.EncodeInputRequest(request)
	if err != nil {
		t.Fatal(err)
	}
	if n, err := conn.Write(frame); err != nil || n != len(frame) {
		t.Fatalf("send private input request: wrote %d of %d, error = %v", n, len(frame), err)
	}
}

func runnerIntegrationInputReply(t *testing.T, path string, request control.InputRequest) (control.InputReply, error) {
	t.Helper()
	conn := runnerIntegrationDialInput(t, path)
	defer conn.Close()
	runnerIntegrationWriteInput(t, conn, request)
	frame, err := control.ReadReply(conn, time.Now().Add(runnerProcessTestBudget))
	if err != nil {
		return control.InputReply{}, fmt.Errorf("read private input reply: %w", err)
	}
	return control.DecodeInputReply(frame.Body, request)
}

func runnerIntegrationWaitForAcceptedInput(t *testing.T, f runnerIntegrationFixture, key string) *broker.InputOperation {
	t.Helper()
	var last *broker.InputOperation
	for deadline := time.Now().Add(runnerProcessTestBudget); time.Now().Before(deadline); time.Sleep(5 * time.Millisecond) {
		input, err := broker.FindInput(f.creator, f.run.RunID, key)
		if err != nil {
			t.Fatal(err)
		}
		last = input
		if input != nil && input.State == "accepted" {
			return input
		}
	}
	t.Fatalf("missing accepted receipt after reply loss, last receipt = %+v", last)
	return nil
}

func runnerIntegrationCountInputRows(t *testing.T, conn *sqlite3.Conn, runID int64) int64 {
	t.Helper()
	stmt, _, err := conn.Prepare("SELECT count(*) FROM member_input_operations WHERE run_id = ?1")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.BindInt64(1, runID); err != nil {
		t.Fatal(err)
	}
	if !stmt.Step() {
		t.Fatalf("read private receipt count: %v", stmt.Err())
	}
	return stmt.ColumnInt64(0)
}

type runnerIntegrationFixture struct {
	runner, creator *sqlite3.Conn
	run             broker.RunRecord
	paths           artifact.Paths
	descriptor      artifact.LaunchDescriptor
}

func newRunnerIntegrationFixture(t *testing.T, creator host.ProcessIdentity) runnerIntegrationFixture {
	t.Helper()
	return newRunnerIntegrationFixtureForNative(t, creator, "native")
}

func newRunnerIntegrationFixtureForNative(t *testing.T, creator host.ProcessIdentity, nativeMode string) runnerIntegrationFixture {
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
	spec.Argv = []string{spec.Argv[0], "-test.run=^TestMemberRunnerIntegrationPrivateChild$", "--", nativeMode}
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
	case "input":
		runnerIntegrationInputChild(t)
	default:
		t.Fatal("unknown integrated runner fixture mode")
	}
}

const (
	runnerIntegrationLiteral         = "fixture literal ;$"
	runnerIntegrationInputBarrier    = "manual-barrier\r"
	runnerIntegrationBarrierAck      = "native-barrier-received\r\n"
	runnerIntegrationOccupied        = "private human draft"
	runnerIntegrationClearDraft      = "clear-fixture-draft\r"
	runnerIntegrationDeferredLiteral = "deferred fixture ;$"
)

func runnerIntegrationComposer(size terminal.Size, literal string) string {
	text := literal
	if literal == "" {
		text = "\x1b[2mAsk Codex\x1b[0m"
	}
	border := strings.Repeat("─", int(size.Cols))
	return fmt.Sprintf("\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[%d;1H%s\r\n\x1b[1m›\x1b[0m %s\r\n%s\r\n  GPT-6\x1b[%d;%dH",
		int(size.Rows)-3, border, text, border, int(size.Rows)-2, len(literal)+3)
}

func runnerIntegrationInputChild(t *testing.T) {
	attached, err := terminal.NewAttachedTerminal(os.Stdin)
	if err != nil {
		t.Fatal(err)
	}
	defer attached.Close()
	if err := attached.EnterRaw(); err != nil {
		t.Fatal(err)
	}
	size, err := attached.Size()
	if err != nil {
		t.Fatal(err)
	}
	termination := make(chan os.Signal, 1)
	signal.Notify(termination, syscall.SIGTERM)
	defer signal.Stop(termination)
	write := func(data string) {
		if _, err := io.WriteString(os.Stdout, data); err != nil {
			t.Fatal(err)
		}
	}
	readExact := func(want string) {
		got := make([]byte, len(want))
		if n, err := io.ReadFull(os.Stdin, got); err != nil || string(got) != want {
			t.Fatalf("native received %q, error = %v, want %q", got[:n], err, want)
		}
	}
	write(runnerIntegrationComposer(size, ""))
	submit := func(literal string) {
		readExact("\x1b[200~" + literal + "\x1b[201~")
		write(runnerIntegrationComposer(size, literal))
		readExact("\r")
		write(runnerIntegrationComposer(size, ""))
	}
	submit(runnerIntegrationLiteral)
	readExact(runnerIntegrationInputBarrier)
	write(runnerIntegrationBarrierAck)
	write(runnerIntegrationComposer(size, runnerIntegrationOccupied))
	readExact(runnerIntegrationClearDraft)
	write(runnerIntegrationComposer(size, ""))
	submit(runnerIntegrationDeferredLiteral)
	select {
	case <-termination:
		os.Exit(runnerIntegrationCode)
	case <-time.After(3 * runnerProcessTestBudget):
		t.Fatal("private input native did not receive shutdown TERM")
	}
}
