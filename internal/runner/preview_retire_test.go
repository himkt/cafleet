//go:build darwin || linux

package runner

import (
	"bytes"
	"fmt"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/ncruces/go-sqlite3"
)

func TestMemberShutdownRetiresUnaccountedPreviewOnlyForCurrentOwner(t *testing.T) {
	for _, stale := range []bool{false, true} {
		name := "current owner"
		if stale {
			name = "stale owner"
		}
		t.Run(name, func(t *testing.T) {
			events, f, lock := previewRetireTestFixture(t)
			head := f.queue(t, "unaccounted notification")
			later := f.queue(t, "later notification")
			attempt := previewRetireTestUnaccounted(t, f, head)
			deadline := time.Now().Add(runnerProcessTestBudget)
			exit := lifecycle.ChildExit{Kind: lifecycle.ChildExitCode, Value: 7}
			events.GateShutdown(deadline)
			if pending, gaps, err := events.FinishEventsUntil(deadline, &exit); err != nil || pending != 0 || gaps != 0 {
				t.Fatalf("final event work = pending %d, gaps %d, error %v", pending, gaps, err)
			}
			if stale {
				previewTestExec(t, f.peer, fmt.Sprintf(`UPDATE member_runs SET owner_epoch=owner_epoch+1,
					owner_pid=104, owner_start_identity='replacement-owner' WHERE run_id=%d`, f.run.RunID))
			}
			before := handshakeReadRun(t, f.peer, f.run.RunID)
			beforeDiagnostics := previewRetireTestDiagnostics(t, f)
			preview := &servicePreviewRetirement{run: f.run, placement: f.options.Placement, attempt: attempt}

			err := events.RecordCleanup(lifecycle.NewShutdownOutcome(&exit, nil), deadline, lock, preview)
			after := handshakeReadRun(t, f.peer, f.run.RunID)
			diagnostics := previewRetireTestDiagnostics(t, f)
			actual, readErr := broker.GetMessage(f.peer, head.MessageID)
			if readErr != nil {
				t.Fatal(readErr)
			}
			if stale {
				if err == nil || !strings.Contains(err.Error(), "owner") {
					t.Fatalf("stale cleanup = %v; want runtime ownership refusal", err)
				}
				f.requireMessage(t, head.MessageID, "queued", true)
				if actual != head || previewRetireTestReservation(t, f.peer, head.MessageID) != attempt.ReservedAt {
					t.Fatalf("stale cleanup changed the reserved message: %+v; want %+v at %s", actual, head, attempt.ReservedAt)
				}
				if !reflect.DeepEqual(after, before) || !reflect.DeepEqual(diagnostics, beforeDiagnostics) {
					t.Fatalf("stale cleanup changed the replacement owner's run or diagnostics: %+v, %+v", after, diagnostics)
				}
			} else {
				if err != nil {
					t.Fatal(err)
				}
				f.requireMessage(t, head.MessageID, "uncertain", false)
				want := head
				want.StatusState, want.StatusTimestamp = "uncertain", attempt.AttemptedAt
				if actual != want {
					t.Fatalf("retired message = %+v; want %+v", actual, want)
				}
				if after.Status != "exited" || after.CleanupState != "complete" || after.Owner() != before.Owner() {
					t.Fatalf("cleanup and retirement did not commit together: %+v", after)
				}
				wantDiagnostic := fmt.Sprintf("message %d: reserved preview retired at runner shutdown", head.MessageID)
				if len(diagnostics) != len(beforeDiagnostics)+1 || diagnostics[0].Source != "preview_sweep" ||
					diagnostics[0].Message != wantDiagnostic || diagnostics[0].Count != 1 {
					t.Fatalf("cleanup diagnostics = %+v; want one retirement diagnostic %q", diagnostics, wantDiagnostic)
				}
			}
			f.requireMessage(t, later.MessageID, "queued", false)
			unchanged, err := broker.GetMessage(f.peer, later.MessageID)
			if err != nil || unchanged != later {
				t.Fatalf("later queued message = %+v, %v; want %+v", unchanged, err, later)
			}
		})
	}
}

func previewRetireTestFixture(t *testing.T) (*serviceEvents, *runnerPreviewFixture, *artifact.RunLock) {
	t.Helper()
	registry := newRunnerIntegrationFixture(t, host.ProcessIdentity{PID: 101, StartIdentity: "fixture-creator"})
	conn := registry.creator
	previewTestExec(t, conn, fmt.Sprintf(`UPDATE member_runs SET owner_kind='runner',owner_epoch=2,
		owner_pid=102,owner_start_identity='fixture-runner',runner_pid=102,runner_start_identity='fixture-runner'
		WHERE run_id=%d`, registry.run.RunID))
	starting := handshakeReadRun(t, conn, registry.run.RunID)
	lock, err := artifact.AcquireRunLock(conn, starting.Owner())
	if err != nil || lock == nil {
		t.Fatalf("acquire test runner lock: %v", err)
	}
	t.Cleanup(func() {
		if err := lock.Close(); err != nil {
			t.Error(err)
		}
	})
	events, err := newServiceEvents(starting, time.Now().Add(runnerProcessTestBudget))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := events.Close(); err != nil {
			t.Error(err)
		}
	})
	registry.publishPrepared(t, starting.OwnerEpoch)
	previewTestExec(t, conn, fmt.Sprintf(`UPDATE member_runs SET status='running',child_pid=103,
		child_start_identity='fixture-child',started_at='2026-01-01T00:00:00Z' WHERE run_id=%d`, starting.RunID))
	run := handshakeReadRun(t, conn, starting.RunID)
	if err := events.Started(run); err != nil {
		t.Fatal(err)
	}
	member, err := broker.ActiveMember(conn, run.MemberID)
	if err != nil {
		t.Fatal(err)
	}
	f := &runnerPreviewFixture{conn: conn, peer: registry.runner, run: run, sender: run.DirectorMemberID, now: time.Now()}
	f.options = PreviewOptions{
		RecipientID: run.MemberID, Source: "member", Backend: backend.Codex, Framing: "plain",
		DatabaseURL: "sqlite:///" + run.DatabaseIdentity.CanonicalPath(), Placement: member.Placement,
		Now: func() time.Time { return f.now },
		Validate: func(tx *sqlite3.Conn) (bool, error) {
			_, err := broker.ValidateOwner(tx, run.Owner())
			return err == nil, err
		},
	}
	f.preview, err = NewPreview(conn, f.options)
	if err != nil {
		t.Fatal(err)
	}
	return events, f, lock
}

func previewRetireTestUnaccounted(t *testing.T, f *runnerPreviewFixture, head broker.Message) *broker.PreviewAttempt {
	t.Helper()
	if err := f.conn.BusyTimeout(0); err != nil {
		t.Fatal(err)
	}
	originalValidate := f.preview.options.Validate
	originalNow := f.preview.options.Now
	reservedAt := previewStamp(f.now)
	attemptAt := f.now.Add(20 * time.Millisecond)
	now := f.now
	f.preview.options.Now = func() time.Time { return now }
	f.preview.options.Validate = func(tx *sqlite3.Conn) (bool, error) {
		if previewRetireTestReservation(t, tx, head.MessageID) != "" {
			now = attemptAt
		}
		return originalValidate(tx)
	}
	defer func() {
		f.preview.options.Validate = originalValidate
		f.preview.options.Now = originalNow
		if !f.peer.GetAutocommit() {
			if err := f.peer.Exec("ROLLBACK"); err != nil {
				t.Error(err)
			}
		}
	}()
	var child bytes.Buffer
	guardedWriter := f.writer(t, &child, head.MessageID)
	report, err := f.preview.Step(f.observation(t, 1, ""), f.deadline(), func(data []byte, deadline time.Time) (int, error) {
		// The reader sees the committed reservation and prevents the later accounting commit.
		previewTestExec(t, f.peer, "BEGIN")
		if stamp := previewRetireTestReservation(t, f.peer, head.MessageID); stamp != reservedAt {
			t.Fatalf("reservation at native write = %q; want %q", stamp, reservedAt)
		}
		return guardedWriter(data, deadline)
	})
	if !f.peer.GetAutocommit() {
		previewTestExec(t, f.peer, "ROLLBACK")
	}
	if err != nil || report.Reason != "accounting_pending" ||
		child.String() != previewTestEnvelope(head)+"body: "+head.Text {
		t.Fatalf("unaccounted preview = %+v, %v; child accepted %q", report, err, child.String())
	}
	f.requireMessage(t, head.MessageID, "queued", true)
	attempt := f.preview.RetirementEvidence()
	want := broker.PreviewAttempt{Recipient: f.run.MemberID, MessageID: head.MessageID, ReservedAt: reservedAt, AttemptedAt: previewStamp(attemptAt)}
	if attempt == nil || *attempt != want {
		t.Fatalf("retirement evidence = %+v; want %+v", attempt, want)
	}
	return attempt
}

func previewRetireTestReservation(t *testing.T, conn *sqlite3.Conn, id int64) string {
	t.Helper()
	var stamp string
	err := previewStatement(conn, "SELECT preview_reserved_at FROM messages WHERE message_id=?1", func(stmt *sqlite3.Stmt) error {
		if !stmt.Step() {
			return fmt.Errorf("read reservation for message %d: %v", id, stmt.Err())
		}
		stamp = stmt.ColumnText(0)
		return nil
	}, id)
	if err != nil {
		t.Fatal(err)
	}
	return stamp
}

func previewRetireTestDiagnostics(t *testing.T, f *runnerPreviewFixture) []broker.RunnerDiagnosticEntry {
	t.Helper()
	diagnostics, err := broker.LatestRunnerDiagnostics(f.peer, f.run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	return diagnostics
}
