package broker

import (
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const eventTime = "2026-10-26T10:00:00.000000+00:00"

const eventSyncMessage = `
	UPDATE messages SET text=(SELECT payload_json FROM member_runtime_events WHERE event_id=51)
	WHERE message_id=61;`

func TestVerifiedMessageEventIDFollowsCommittedAssociation(t *testing.T) {
	conn, _ := eventFixture(t)
	original := eventAssertBound(t, conn)
	message, id, err := eventRead(t, conn, 62)
	if err != nil || id != nil || message.Text != original {
		t.Fatalf("unbound message with identical body: message=%+v event=%v error=%v", message, id, err)
	}

	eventExec(t, conn, `
		UPDATE member_runtime_events SET payload_json=' ' || payload_json WHERE event_id=51;
		UPDATE members SET status='deregistered' WHERE member_id IN (11,12);
		UPDATE fleets SET deleted_at=created_at WHERE fleet_id=1;`)
	eventAssertBound(t, conn)
}

func TestVerifiedMessageEventIDRejectsInconsistentHistory(t *testing.T) {
	cases := []struct {
		name string
		sql  string
	}{
		{"linked sender", `UPDATE messages SET from_member_id=13 WHERE message_id=61;`},
		{"linked recipient", `UPDATE messages SET to_member_id=13 WHERE message_id=61;`},
		{"linked text bytes", `UPDATE messages SET text=' ' || text WHERE message_id=61;`},
		{"run ownership", `UPDATE fleets SET director_member_id=13 WHERE fleet_id=1;`},
		{"interaction belongs to another run", `UPDATE member_interactions SET run_id=32 WHERE interaction_id=41;`},
		{"durable database identity", `
			UPDATE runtime_database_identity SET instance_id=
				(CASE substr(instance_id,1,1) WHEN 'a' THEN 'b' ELSE 'a' END) || substr(instance_id,2);`},
		{"destination conflict", `
			PRAGMA ignore_check_constraints=ON;
			UPDATE member_runtime_events SET archive_reason='member_inactive' WHERE event_id=51;
			PRAGMA ignore_check_constraints=OFF;`},
		{"paired payload and message differ from event row", `
			UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.event_seq',2) WHERE event_id=51;` + eventSyncMessage},
		{"paired payload and message contain a forged action", `
			UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.director_action.inspect_argv[3]','42') WHERE event_id=51;` + eventSyncMessage},
		{"paired evidence has a stale digest", `
			UPDATE member_interactions SET evidence_json=json_set(evidence_json,'$.screen_seq',121) WHERE interaction_id=41;
			UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.evidence.screen_seq',121) WHERE event_id=51;` + eventSyncMessage},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			conn, _ := eventFixture(t)
			eventAssertBound(t, conn)
			eventExec(t, conn, tc.sql)
			_, id, err := eventRead(t, conn, 61)
			if err == nil || id != nil {
				t.Fatalf("inconsistent event: id=%v error=%v", id, err)
			}
		})
	}
}

func TestVerifiedMessageEventIDRejectsByteIdenticalDatabaseCopy(t *testing.T) {
	conn, path := eventFixture(t)
	original := eventAssertBound(t, conn)
	body, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	copyPath := filepath.Join(t.TempDir(), "copy.db")
	if err := os.WriteFile(copyPath, body, 0o600); err != nil {
		t.Fatal(err)
	}
	copied := eventOpen(t, copyPath)
	message, id, err := eventRead(t, copied, 61)
	if message.Text != original {
		t.Fatal("database copy did not preserve the linked inbox text")
	}
	if err == nil || id != nil {
		t.Fatalf("copied event: id=%v error=%v", id, err)
	}
	eventAssertBound(t, conn)
}

func eventFixture(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(dir, "event.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := eventOpen(t, path)
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("database is missing filesystem identity")
	}
	const metadata = `{"backend":"codex","native_version":"0.177.3","rule_id":"codex-exec-approval","screen_seq":120}`
	evidence := fmt.Sprintf(`%s,"evidence_digest":"%x"}`, metadata[:len(metadata)-1], sha256.Sum256([]byte(metadata)))
	eventExec(t, conn, fmt.Sprintf(`
		INSERT INTO fleets (fleet_id,name,created_at) VALUES (1,'Fixture Fleet',%[1]s);
		INSERT INTO members (member_id,fleet_id,name,status,registered_at) VALUES
			(11,1,'Director','active',%[1]s),(12,1,'Member','active',%[1]s),(13,1,'Other','active',%[1]s);
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_runs (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,
			launch_nonce,runtime_path,resolved_mode,status,native_version,owner_epoch,owner_kind,
			owner_pid,owner_start_identity,cleanup_state)
		SELECT run_id,member_id,1,11,'codex',json_object('canonical_path',%[2]s,'device',%[3]d,'inode',%[4]d,
			'instance_id',instance_id),lower(hex(zeroblob(32))),%[5]s,'on-request','running','0.177.3',2,
			'runner',1,'fixture-start','incomplete'
		FROM runtime_database_identity CROSS JOIN
			(SELECT 31 AS run_id,12 AS member_id UNION ALL SELECT 32,13);
		INSERT INTO member_interactions (interaction_id,run_id,episode_seq,classification,opened_at,evidence_json)
		VALUES (41,31,1,'permission_request',%[1]s,%[6]s);
		INSERT INTO messages (message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
		VALUES (61,12,11,%[1]s,'queued',%[1]s,''), (62,12,11,%[1]s,'queued',%[1]s,'');
		INSERT INTO member_runtime_events (event_id,run_id,event_seq,interaction_id,kind,observed_at,payload_json,message_id)
		VALUES (51,31,1,41,'interaction_opened',%[1]s,json_object(
			'event_id',51,'run_id',31,'event_seq',1,'member_id',12,'fleet_id',1,'director_member_id',11,
			'kind','interaction_opened','interaction_id',41,'classification','permission_request',
			'observed_at',%[1]s,'source','runner_screen','evidence',json(%[6]s),
			'director_action',json_object('kind','review_permission_request',
				'instruction','Verify the event and inspect the current request under the Director''s approval policy.',
				'inspect_argv',json_array('cafleet','permission','inspect','41','--event-id','51','--from-member-id','11',
					'--json','--database-url','sqlite:///' || %[2]s))),61);
		UPDATE messages SET text=(SELECT payload_json FROM member_runtime_events WHERE event_id=51);`,
		sqlite3.Quote(eventTime), sqlite3.Quote(path), uint64(stat.Dev), uint64(stat.Ino),
		sqlite3.Quote(filepath.Join(dir, "runtime")), sqlite3.Quote(evidence)))
	return conn, path
}

func eventOpen(t *testing.T, path string) *sqlite3.Conn {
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

func eventExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatalf("event fixture SQL: %v", err)
	}
}

func eventAssertBound(t *testing.T, conn *sqlite3.Conn) string {
	t.Helper()
	message, id, err := eventRead(t, conn, 61)
	if err != nil || id == nil || *id != 51 {
		t.Fatalf("bound event: id=%v error=%v", id, err)
	}
	return message.Text
}

func eventRead(t *testing.T, conn *sqlite3.Conn, messageID int64) (Message, *int64, error) {
	t.Helper()
	tx := conn.Begin()
	defer func() {
		if err := tx.Rollback(); err != nil {
			t.Errorf("close event read transaction: %v", err)
		}
	}()
	message, err := GetMessage(conn, messageID)
	if err != nil {
		t.Fatalf("select message %d: %v", messageID, err)
	}
	id, err := VerifiedMessageEventID(conn, message)
	if conn.GetAutocommit() {
		t.Fatal("event verification ended the caller's read transaction")
	}
	return message, id, err
}
