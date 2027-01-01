package delivery

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"syscall"
	"testing"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

const (
	previewCreatedAt   = "2026-02-03T01:02:05+00:00"
	previewReservedAt  = "2026-02-03T01:02:10+00:00"
	previewAttemptedAt = "2026-02-03T01:02:11+00:00"
	previewCompletedAt = "2026-02-03T01:02:12+00:00"
	previewLaterAt     = "2026-02-03T01:02:16+00:00"
)

type previewFixture struct {
	path   string
	runner *sqlite3.Conn
	peer   *sqlite3.Conn
	owner  PreviewOwner
}

func newPreviewFixture(t *testing.T) previewFixture {
	t.Helper()
	path := filepath.Join(t.TempDir(), "preview.db")
	runner := openPreviewFixtureDB(t, path)
	execPreviewFixtureSQL(t, runner, "PRAGMA journal_mode=DELETE; "+cafleet.SchemaSQL)
	execPreviewFixtureSQL(t, runner, fmt.Sprintf(`
		INSERT INTO cafleet_database VALUES (1, %s);
		INSERT INTO fleets (fleet_id, name, created_at) VALUES (1, 'private fixture', %[2]s);
		INSERT INTO members (member_id, fleet_id, name, status, registered_at) VALUES
			(1, 1, 'Director', 'active', %[2]s), (2, 1, 'Member', 'active', %[2]s);
		UPDATE fleets SET director_member_id=1 WHERE fleet_id=1;
		INSERT INTO messages
			(message_id, from_member_id, to_member_id, created_at, status_state, status_timestamp, text)
		VALUES (1, 1, 2, %[2]s, 'queued', %[2]s, 'hi'),
		       (2, 1, 2, %[2]s, 'queued', %[2]s, 'next');
	`, sqlite3.Quote(cafleet.Version), sqlite3.Quote(previewCreatedAt)))

	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(canonical)
	if err != nil {
		t.Fatal(err)
	}
	file, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("fixture requires database device and inode")
	}
	instanceRow := previewRow(t, runner, "SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1", 1)
	instanceID, ok := instanceRow[0].(string)
	if !ok || len(instanceID) != 32 {
		t.Fatalf("fixture requires the persisted SQLite instance ID, got %v", instanceRow[0])
	}
	identity, err := json.Marshal(map[string]any{
		"canonical_path": canonical,
		"device":         uint64(file.Dev),
		"inode":          file.Ino,
		"instance_id":    instanceID,
	})
	if err != nil {
		t.Fatal(err)
	}
	owner := PreviewOwner{
		RunID: 1, Epoch: 3, PID: int64(os.Getpid()), Kind: "runner",
		StartIdentity: "fixture-runner-start", DatabaseIdentityJSON: string(identity),
	}
	execPreviewFixtureSQL(t, runner, fmt.Sprintf(`
		INSERT INTO member_runs
			(run_id, member_id, fleet_id, director_member_id, backend, database_identity_json,
			 launch_nonce, runtime_path, resolved_mode, status, owner_epoch, owner_kind,
			 owner_pid, owner_start_identity, cleanup_state, runner_pid, runner_start_identity)
		VALUES (1, 2, 1, 1, 'codex', %s, printf('%%064x', 1), %s, 'approve-for-me',
			'running', %d, 'runner', %d, %[5]s, 'incomplete', %[4]d, %[5]s);
	`, sqlite3.Quote(string(identity)), sqlite3.Quote(filepath.Dir(canonical)), owner.Epoch,
		owner.PID, sqlite3.Quote(owner.StartIdentity)))
	return previewFixture{path: canonical, runner: runner, peer: openPreviewFixtureDB(t, canonical), owner: owner}
}

func openPreviewFixtureDB(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := sqlite3.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	execPreviewFixtureSQL(t, conn, "PRAGMA foreign_keys=ON; PRAGMA busy_timeout=0;")
	return conn
}

func execPreviewFixtureSQL(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatalf("fixture SQL: %v", err)
	}
}

func previewRow(t *testing.T, conn *sqlite3.Conn, sql string, columns int) []any {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if !stmt.Step() {
		t.Fatalf("expected one row for %q: %v", sql, stmt.Err())
	}
	row := make([]any, columns)
	if err := stmt.Columns(row...); err != nil {
		t.Fatal(err)
	}
	if stmt.Step() || stmt.Err() != nil {
		t.Fatalf("expected exactly one row for %q: %v", sql, stmt.Err())
	}
	return row
}

func assertPreviewMessage(t *testing.T, conn *sqlite3.Conn, id int64, state, stamp string, reservation any) {
	t.Helper()
	row := previewRow(t, conn, fmt.Sprintf(
		"SELECT status_state, status_timestamp, preview_reserved_at FROM messages WHERE message_id=%d", id), 3)
	if row[0] != state || row[1] != stamp || row[2] != reservation {
		t.Fatalf("message %d = %v, want state %q, timestamp %q, reservation %v", id, row, state, stamp, reservation)
	}
}

func previewAttempt(id int64, body string) PreviewAttempt {
	return PreviewAttempt{
		MessageID: id, ReservedAt: previewReservedAt, AttemptedAt: previewAttemptedAt, CompletedAt: previewCompletedAt,
		Literal: fmt.Appendf(nil, "[cafleet #%d from #1] resume your work if something was running | body: %s", id, body),
	}
}

type previewWriter func([]byte) (int, error)

func (write previewWriter) Write(data []byte) (int, error) {
	return write(data)
}

func TestPreviewReservesOnlyTheSelectedHead(t *testing.T) {
	f := newPreviewFixture(t)
	preview := NewPreview(f.runner, f.owner)
	first, second := previewAttempt(1, "hi"), previewAttempt(2, "next")
	var child bytes.Buffer
	if result, err := preview.Deliver(second, &child); result != PreviewHeld || err != nil {
		t.Fatalf("later message: result %v, error %v", result, err)
	}
	execPreviewFixtureSQL(t, f.peer, "UPDATE messages SET preview_reserved_at="+sqlite3.Quote(previewReservedAt)+" WHERE message_id=2")
	if result, err := preview.Deliver(first, &child); result != PreviewHeld || err != nil {
		t.Fatalf("older message with a reserved head: result %v, error %v", result, err)
	}
	if child.Len() != 0 {
		t.Fatalf("held deliveries wrote child bytes %q", child.Bytes())
	}
	assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, nil)
	assertPreviewMessage(t, f.peer, 2, "queued", previewCreatedAt, previewReservedAt)
}

func TestPreviewRecordsAcceptedChildBytes(t *testing.T) {
	for _, tc := range []struct {
		name        string
		accepted    func(int) int
		writeErr    error
		want        PreviewResult
		state       string
		statusStamp string
	}{
		{"zero", func(int) int { return 0 }, io.ErrClosedPipe, PreviewHeld, "queued", previewCreatedAt},
		{"partial", func(n int) int { return n / 2 }, io.ErrClosedPipe, PreviewUncertain, "uncertain", previewAttemptedAt},
		{"complete", func(n int) int { return n }, nil, PreviewRecorded, "sent", previewCompletedAt},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newPreviewFixture(t)
			preview := NewPreview(f.runner, f.owner)
			attempt := previewAttempt(1, "hi")
			var child bytes.Buffer
			result, err := preview.Deliver(attempt, previewWriter(func(data []byte) (int, error) {
				assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, previewReservedAt)
				n := tc.accepted(len(data))
				child.Write(data[:n])
				return n, tc.writeErr
			}))
			if result != tc.want || (err != nil) != (tc.writeErr != nil) {
				t.Fatalf("deliver: result %v, error %v", result, err)
			}
			if want := attempt.Literal[:tc.accepted(len(attempt.Literal))]; !bytes.Equal(child.Bytes(), want) {
				t.Fatalf("child received %q, want %q", child.Bytes(), want)
			}
			assertPreviewMessage(t, f.peer, 1, tc.state, tc.statusStamp, nil)
			assertPreviewMessage(t, f.peer, 2, "queued", previewCreatedAt, nil)
		})
	}
}

func holdPreviewReadLock(t *testing.T, f previewFixture) {
	t.Helper()
	// In DELETE mode this reader permits the write transaction but blocks its commit.
	execPreviewFixtureSQL(t, f.peer, "BEGIN")
	t.Cleanup(func() {
		if !f.peer.GetAutocommit() {
			execPreviewFixtureSQL(t, f.peer, "ROLLBACK")
		}
	})
	assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, previewReservedAt)
}

func TestPreviewRetriesOnlyTheOriginalAccounting(t *testing.T) {
	for _, change := range []string{"unchanged", "replacement reservation", "new owner epoch"} {
		t.Run(change, func(t *testing.T) {
			f := newPreviewFixture(t)
			preview := NewPreview(f.runner, f.owner)
			first, second := previewAttempt(1, "hi"), previewAttempt(2, "next")
			var child bytes.Buffer
			result, err := preview.Deliver(first, previewWriter(func(data []byte) (int, error) {
				holdPreviewReadLock(t, f)
				return child.Write(data)
			}))
			if result != PreviewPending || err != nil {
				t.Fatalf("contended accounting: result %v, error %v", result, err)
			}
			if !f.runner.GetAutocommit() {
				t.Fatal("contended accounting left a write transaction active")
			}
			execPreviewFixtureSQL(t, f.peer, "ROLLBACK")
			assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, previewReservedAt)
			if result, err := preview.Deliver(second, &child); result != PreviewHeld || err != nil {
				t.Fatalf("next message during accounting: result %v, error %v", result, err)
			}

			reservation := previewReservedAt
			switch change {
			case "replacement reservation":
				reservation = previewLaterAt
				execPreviewFixtureSQL(t, f.peer, "UPDATE messages SET preview_reserved_at="+sqlite3.Quote(reservation)+" WHERE message_id=1")
			case "new owner epoch":
				execPreviewFixtureSQL(t, f.peer, "UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=1")
			}
			result, err = preview.RetryAccounting()
			if change == "unchanged" {
				if result != PreviewRecorded || err != nil {
					t.Fatalf("retry: result %v, error %v", result, err)
				}
				assertPreviewMessage(t, f.peer, 1, "sent", previewCompletedAt, nil)
			} else {
				if result != PreviewFenced || err == nil {
					t.Fatalf("stale retry: result %v, error %v", result, err)
				}
				assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, reservation)
			}
			if !bytes.Equal(child.Bytes(), first.Literal) {
				t.Fatalf("child received %q, want only the original literal %q", child.Bytes(), first.Literal)
			}
			assertPreviewMessage(t, f.peer, 2, "queued", previewCreatedAt, nil)
		})
	}
}

func TestPreviewFencesPartialWriteAndRecoversPersistedReservation(t *testing.T) {
	f := newPreviewFixture(t)
	preview := NewPreview(f.runner, f.owner)
	first, second := previewAttempt(1, "hi"), previewAttempt(2, "next")
	var child bytes.Buffer
	prefix := first.Literal[:len(first.Literal)/2]
	result, err := preview.Deliver(first, previewWriter(func(data []byte) (int, error) {
		holdPreviewReadLock(t, f)
		child.Write(data[:len(prefix)])
		return len(prefix), io.ErrClosedPipe
	}))
	if result != PreviewFenced || err == nil {
		t.Fatalf("could not account for partial write: result %v, error %v", result, err)
	}
	execPreviewFixtureSQL(t, f.peer, "ROLLBACK")
	assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, previewReservedAt)
	if result, err := preview.Deliver(second, &child); result != PreviewFenced || err != nil {
		t.Fatalf("next message after partial write: result %v, error %v", result, err)
	}
	if !bytes.Equal(child.Bytes(), prefix) {
		t.Fatalf("child received %q, want only the accepted prefix %q", child.Bytes(), prefix)
	}
	if err := f.runner.Close(); err != nil {
		t.Fatal(err)
	}

	reopened := openPreviewFixtureDB(t, f.path)
	reconciler := f.owner
	reconciler.Epoch++
	reconciler.Kind = "reconciler"
	reconciler.StartIdentity = "fixture-reconciler-start"
	execPreviewFixtureSQL(t, reopened, `
		CREATE TEMP TRIGGER reject_preview_retirement BEFORE UPDATE OF status_state ON messages
		WHEN OLD.message_id=1 AND NEW.status_state='uncertain'
		BEGIN SELECT RAISE(ABORT, 'injected preview retirement failure'); END;
	`)
	if _, err := RecoverPreview(reopened, f.owner, reconciler); err == nil {
		t.Fatal("recovery succeeded despite the failed reservation retirement")
	}
	assertPreviewMessage(t, f.peer, 1, "queued", previewCreatedAt, previewReservedAt)
	epoch := previewRow(t, f.peer, "SELECT owner_epoch FROM member_runs WHERE run_id=1", 1)
	if epoch[0] != f.owner.Epoch {
		t.Fatalf("failed retirement advanced the owner epoch to %v", epoch[0])
	}
	execPreviewFixtureSQL(t, reopened, "DROP TRIGGER reject_preview_retirement")
	id, err := RecoverPreview(reopened, f.owner, reconciler)
	if err != nil || id != first.MessageID {
		t.Fatalf("recover abandoned reservation: message %d, error %v", id, err)
	}
	assertPreviewMessage(t, f.peer, 1, "uncertain", previewReservedAt, nil)
	assertPreviewMessage(t, f.peer, 2, "queued", previewCreatedAt, nil)
	run := previewRow(t, f.peer, "SELECT owner_epoch, owner_kind, owner_start_identity, status FROM member_runs WHERE run_id=1", 4)
	if run[0] != reconciler.Epoch || run[1] != "reconciler" || run[2] != reconciler.StartIdentity || run[3] != "recovering" {
		t.Fatalf("unexpected recovery owner and status: %v", run)
	}
	if _, err := RecoverPreview(reopened, f.owner, reconciler); err == nil {
		t.Fatal("accepted stale recovery ownership")
	}
	stalePreview := NewPreview(reopened, f.owner)
	if result, err := stalePreview.Deliver(second, &child); result != PreviewFenced || err == nil {
		t.Fatalf("late prior owner: result %v, error %v", result, err)
	}
	assertPreviewMessage(t, f.peer, 1, "uncertain", previewReservedAt, nil)
	assertPreviewMessage(t, f.peer, 2, "queued", previewCreatedAt, nil)
	if !bytes.Equal(child.Bytes(), prefix) {
		t.Fatalf("stale owner changed child bytes to %q", child.Bytes())
	}
}
