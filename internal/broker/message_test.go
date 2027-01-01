package broker

import (
	"fmt"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestSendMessageCommitsQueuedRecord(t *testing.T) {
	writer, path := messageTestFixture(t)
	reader := messageTestOpen(t, path)
	const body = "'quoted'; --\n日本語\x00suffix"
	before := time.Now().Truncate(time.Microsecond)
	sent, err := SendMessage(writer, 11, 12, body)
	if err != nil {
		t.Fatal(err)
	}
	if sent.MessageID <= 0 || sent.FromMemberID != 11 || sent.ToMemberID != 12 ||
		sent.StatusState != "queued" || sent.StatusTimestamp != sent.CreatedAt || sent.Text != body {
		t.Fatalf("unexpected queued message: %+v", sent)
	}
	const timestampLayout = "2006-01-02T15:04:05.000000+00:00"
	created, err := time.Parse(timestampLayout, sent.CreatedAt)
	if err != nil || created.Before(before) || created.After(time.Now()) {
		t.Fatalf("invalid creation timestamp %q: %v", sent.CreatedAt, err)
	}
	if got, err := GetMessage(reader, sent.MessageID); err != nil || got != sent {
		t.Fatalf("committed message = %+v, %v; want %+v", got, err, sent)
	}
	if got := messageTestCount(t, reader, "SELECT COUNT(*) FROM messages WHERE preview_reserved_at IS NULL"); got != 1 {
		t.Fatalf("committed unreserved messages = %d, want 1", got)
	}
}

func TestSendMessageValidatesLiveFleetAndMembers(t *testing.T) {
	for _, test := range []struct {
		name, setup string
		from, to    int64
		want        string
	}{
		{"missing sender", "", 99, 12, "Sender member not found or not active: 99"},
		{"deregistered sender", "", 13, 12, "Sender member not found or not active: 13"},
		{"missing recipient", "", 11, 99, "Destination member not found: 99"},
		{"deregistered recipient", "", 11, 13, "Destination member not found: 13"},
		{"foreign recipient", "", 11, 21, "members 11 and 21 are not in the same fleet."},
		{"deleted fleet precedes recipient validation", "UPDATE fleets SET deleted_at=created_at WHERE fleet_id=1", 11, 99, "fleet 1 is deleted"},
		{"inactive root Director", "UPDATE members SET status='deregistered' WHERE member_id=10", 11, 12, "fleet 1's root Director (member 10) is not active."},
		{"invalid sender status", "UPDATE members SET status='corrupt' WHERE member_id=11", 11, 12, "invalid stored value for members.status: corrupt"},
		{"invalid recipient status", "UPDATE members SET status='corrupt' WHERE member_id=12", 11, 12, "invalid stored value for members.status: corrupt"},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, _ := messageTestFixture(t)
			if test.setup != "" {
				messageTestExec(t, conn, test.setup)
			}
			_, err := SendMessage(conn, test.from, test.to, "body")
			messageTestError(t, err, test.want)
			if got := messageTestCount(t, conn, "SELECT COUNT(*) FROM messages"); got != 0 || !conn.GetAutocommit() {
				t.Fatalf("rejected send left %d messages, autocommit=%v", got, conn.GetAutocommit())
			}
		})
	}
}

func TestGetMessageUsesCallerTransaction(t *testing.T) {
	conn, path := messageTestFixture(t)
	reader := messageTestOpen(t, path)
	sent, err := SendMessage(conn, 11, 12, "original")
	if err != nil {
		t.Fatal(err)
	}
	messageTestExec(t, conn, "BEGIN")
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			messageTestExec(t, conn, "ROLLBACK")
		}
	})
	messageTestExec(t, conn, `UPDATE messages SET status_state='sent',
		status_timestamp='2026-12-19T12:00:01+00:00', text='uncommitted'`)
	want := sent
	want.StatusState = "sent"
	want.StatusTimestamp = "2026-12-19T12:00:01+00:00"
	want.Text = "uncommitted"
	if got, err := GetMessage(conn, sent.MessageID); err != nil || got != want || conn.GetAutocommit() {
		t.Fatalf("transactional lookup = %+v, %v, autocommit=%v; want %+v", got, err, conn.GetAutocommit(), want)
	}
	if got, err := GetMessage(reader, sent.MessageID); err != nil || got != sent {
		t.Fatalf("independent reader = %+v, %v; want %+v", got, err, sent)
	}
	_, err = GetMessage(conn, sent.MessageID+1)
	messageTestError(t, err, fmt.Sprintf("Message %d not found", sent.MessageID+1))
}

func TestGetMessageRejectsCorruptRow(t *testing.T) {
	for _, test := range []struct {
		name, assignment, want string
	}{
		{"unknown status", "status_state='corrupt'", "invalid stored value for messages.status_state: corrupt"},
		{"blob body", "text=X'FF'", "invalid stored value for messages.text: unexpected SQLite value"},
		{"invalid UTF-8 body", "text=CAST(X'FF' AS TEXT)", "invalid stored value for messages.text: not valid UTF-8"},
		{"noninteger member ID", "from_member_id='wrong'", "invalid stored value for messages.from_member_id: unexpected SQLite value"},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, _ := messageTestFixture(t)
			sent, err := SendMessage(conn, 11, 12, "body")
			if err != nil {
				t.Fatal(err)
			}
			messageTestExec(t, conn, "PRAGMA ignore_check_constraints=ON; PRAGMA foreign_keys=OFF")
			messageTestExec(t, conn, "UPDATE messages SET "+test.assignment)
			_, err = GetMessage(conn, sent.MessageID)
			messageTestError(t, err, test.want)
		})
	}
}

func TestSendMessageCleansUpFailedInsert(t *testing.T) {
	for _, action := range []string{"FAIL", "ROLLBACK"} {
		t.Run(action, func(t *testing.T) {
			conn, path := messageTestFixture(t)
			reader := messageTestOpen(t, path)
			original, err := SendMessage(conn, 11, 11, "existing")
			if err != nil {
				t.Fatal(err)
			}
			messageTestExec(t, conn, fmt.Sprintf(`CREATE TABLE message_effects(body TEXT);
				CREATE TRIGGER message_insert_fault BEFORE INSERT ON messages BEGIN
					INSERT INTO message_effects VALUES (NEW.text);
					SELECT RAISE(%s, 'message insert failed');
				END`, action))
			_, err = SendMessage(conn, 11, 12, "failed")
			if err == nil || !strings.Contains(err.Error(), "message insert failed") || strings.Contains(err.Error(), "roll back message transaction") {
				t.Fatalf("unexpected insert failure: %v", err)
			}
			if !conn.GetAutocommit() {
				t.Fatal("failed insert left a transaction open")
			}
			if got := messageTestCount(t, reader, "SELECT COUNT(*) FROM message_effects"); got != 0 {
				t.Fatalf("failed insert leaked %d trigger side effects", got)
			}
			if got := messageTestCount(t, reader, "SELECT COUNT(*) FROM messages"); got != 1 {
				t.Fatalf("failed insert left %d messages, want only the original", got)
			}
			if got, err := GetMessage(reader, original.MessageID); err != nil || got != original {
				t.Fatalf("original message = %+v, %v; want %+v", got, err, original)
			}
			messageTestExec(t, conn, "DROP TRIGGER message_insert_fault")
			retried, err := SendMessage(conn, 11, 12, "retried")
			if err != nil {
				t.Fatal(err)
			}
			if got, err := GetMessage(reader, retried.MessageID); err != nil || got != retried || retried.MessageID <= original.MessageID {
				t.Fatalf("retry = %+v, %v; want committed %+v after %d", got, err, retried, original.MessageID)
			}
		})
	}
}

func TestSendMessageRollsBackFailedCommit(t *testing.T) {
	conn, path := messageTestFixture(t)
	messageTestExec(t, conn, "PRAGMA journal_mode=DELETE; PRAGMA busy_timeout=0")
	original, err := SendMessage(conn, 11, 12, "existing")
	if err != nil {
		t.Fatal(err)
	}
	reader := messageTestOpen(t, path)
	messageTestExec(t, reader, "BEGIN")
	t.Cleanup(func() {
		if !reader.GetAutocommit() {
			messageTestExec(t, reader, "ROLLBACK")
		}
	})
	if _, err := GetMessage(reader, original.MessageID); err != nil {
		t.Fatal(err)
	}
	_, err = SendMessage(conn, 11, 12, "commit blocked by reader")
	messageTestError(t, err, "database error: database is locked")
	if !conn.GetAutocommit() {
		t.Fatal("commit failure left the writer transaction open")
	}
	messageTestExec(t, reader, "ROLLBACK")
	if got := messageTestCount(t, reader, "SELECT COUNT(*) FROM messages"); got != 1 {
		t.Fatalf("failed commit left %d messages, want only the original", got)
	}
	retried, err := SendMessage(conn, 11, 12, "commit blocked by reader")
	if err != nil {
		t.Fatal(err)
	}
	if got, err := GetMessage(reader, retried.MessageID); err != nil || got != retried {
		t.Fatalf("retry = %+v, %v; want committed %+v", got, err, retried)
	}
}

func messageTestFixture(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "messages.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := messageTestOpen(t, path)
	messageTestExec(t, conn, `INSERT INTO fleets (fleet_id, name, created_at) VALUES
		(1, 'first', '2026-12-19T12:00:00.000000+00:00'),
		(2, 'second', '2026-12-19T12:00:00.000000+00:00');
		WITH fixture(id, fleet, label, status) AS (VALUES
			(10, 1, 'Director', 'active'), (11, 1, 'sender', 'active'),
			(12, 1, 'recipient', 'active'), (13, 1, 'departed', 'deregistered'),
			(20, 2, 'Director', 'active'), (21, 2, 'foreign', 'active')
		)
		INSERT INTO members (member_id, fleet_id, name, status, registered_at)
		SELECT id, fleet, label, status, created_at FROM fixture
		JOIN fleets ON fleets.fleet_id=fixture.fleet;
		UPDATE fleets SET director_member_id=fleet_id*10`)
	return conn, path
}

func messageTestOpen(t *testing.T, path string) *sqlite3.Conn {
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

func messageTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func messageTestCount(t *testing.T, conn *sqlite3.Conn, sql string) int64 {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() {
		t.Fatalf("query %q returned no count: %v", sql, stmt.Err())
	}
	return stmt.ColumnInt64(0)
}

func messageTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
