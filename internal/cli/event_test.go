package cli

import (
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

const eventCLIClosedAt = "2027-01-01T00:00:01.000000+00:00"

type eventCLIFixture struct {
	url, path, payload, evidence, digest string
	conn                                 *sqlite3.Conn
}

func seedEventCLI(t *testing.T, fixture brokerCLI) eventCLIFixture {
	t.Helper()
	url, conn := fixture.database(t, "event")
	seedBrokerFleet(t, conn)
	path, err := filepath.EvalSymlinks(fixture.path("event"))
	if err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("event fixture requires database device and inode")
	}
	const metadata = `{"backend":"codex","native_version":"0.177.3","rule_id":"codex-exec-approval","screen_seq":120}`
	digest := fmt.Sprintf("%x", sha256.Sum256([]byte(metadata)))
	evidence := metadata[:len(metadata)-1] + `,"evidence_digest":"` + digest + `"}`
	payload := fmt.Sprintf(`{"event_id":51,"run_id":31,"event_seq":1,"member_id":2,"fleet_id":1,"director_member_id":1,`+
		`"kind":"interaction_opened","interaction_id":41,"classification":"permission_request","observed_at":%q,`+
		`"source":"runner_screen","evidence":%s,"director_action":{"kind":"review_permission_request",`+
		`"instruction":"Verify the event and inspect the current request under the Director's approval policy.",`+
		`"inspect_argv":["cafleet","permission","inspect","41","--event-id","51","--from-member-id","1","--json","--database-url",%q]}}`,
		brokerCLICreatedAt, evidence, "sqlite:///"+path)
	execBrokerSQL(t, conn, fmt.Sprintf(`
INSERT INTO member_runs
  (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
   status,native_version,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
SELECT 31,2,1,1,'codex',json_object('canonical_path',%[1]s,'device',%[2]d,'inode',%[3]d,'instance_id',instance_id),
       printf('%%064x',31),%[4]s,'approve-for-me','running','0.177.3',3,'runner',41001,'runner-start','incomplete'
FROM runtime_database_identity WHERE singleton_id=1;
INSERT INTO member_interactions (interaction_id,run_id,episode_seq,classification,opened_at,evidence_json)
VALUES (41,31,1,'permission_request',%[5]s,%[6]s);
INSERT INTO messages (message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
VALUES (61,2,1,%[5]s,'sent',%[5]s,%[7]s);
INSERT INTO member_runtime_events (event_id,run_id,event_seq,interaction_id,kind,observed_at,payload_json,message_id)
VALUES (51,31,1,41,'interaction_opened',%[5]s,%[7]s,61);
INSERT INTO member_input_operations (input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at)
VALUES (71,31,'event-fixture','prompt',printf('%%064x',71),'uncertain',%[5]s,%[5]s);
`, sqlite3.Quote(path), uint64(stat.Dev), uint64(stat.Ino), sqlite3.Quote(filepath.Join(fixture.root, "runtime", "member")),
		sqlite3.Quote(brokerCLICreatedAt), sqlite3.Quote(evidence), sqlite3.Quote(payload)))
	return eventCLIFixture{url: url, path: path, payload: payload, evidence: evidence, digest: digest, conn: conn}
}

func (f eventCLIFixture) expectedJSON(historical bool) string {
	status, currentInteraction, closedAt, closeReason := "running", "41", "null", "null"
	unresolved := "[71]"
	if historical {
		status, currentInteraction, closedAt, closeReason = "exited", "null", fmt.Sprintf("%q", eventCLIClosedAt), `"not_visible"`
		unresolved = "[]"
	}
	return fmt.Sprintf(`{"event":%s,"notification_state":"inbox","message_id":61,"archive_reason":null,`+
		`"run":{"run_id":31,"resolved_mode":"approve-for-me","status":%q,"owner_epoch":3,"last_health_at":null,"coverage":"tested",`+
		`"current_interaction_id":%s,"unresolved_input_ids":%s,"owner_kind":"runner","owner_pid":41001,"owner_start_identity":"runner-start",`+
		`"runner_pid":null,"runner_start_identity":null,"child_pid":null,"child_start_identity":null},`+
		`"interaction":{"interaction_id":41,"run_id":31,"episode_seq":1,"classification":"permission_request","evidence_digest":%q,`+
		`"opened_at":%q,"evidence_json":%s,"closed_at":%s,"close_reason":%s}}`+"\n",
		f.payload, status, currentInteraction, unresolved, f.digest, brokerCLICreatedAt, f.evidence, closedAt, closeReason)
}

func TestEventCLIShowReadsCommittedHistoryDuringAnotherTransaction(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		f := seedEventCLI(t, fixture)
		if mode := brokerScalar(t, f.conn, "PRAGMA journal_mode=WAL"); mode != "wal" {
			t.Fatalf("fixture requires WAL mode, got %q", mode)
		}
		execBrokerSQL(t, f.conn, fmt.Sprintf(`
BEGIN IMMEDIATE;
UPDATE member_interactions SET closed_at=%[1]s, close_reason='not_visible' WHERE interaction_id=41;
UPDATE member_input_operations SET state='settled',disposition='not_submitted',updated_at=%[1]s WHERE input_id=71;
UPDATE member_runs SET status='exited',cleanup_state='complete',ended_at=%[1]s,exit_code=0 WHERE run_id=31;
UPDATE fleets SET deleted_at=%[1]s WHERE fleet_id=1;
UPDATE members SET status='deregistered' WHERE fleet_id=1;
`, sqlite3.Quote(eventCLIClosedAt)))
		defer func() {
			if !f.conn.GetAutocommit() {
				execBrokerSQL(t, f.conn, "ROLLBACK;")
			}
		}()
		fixture.check(t, processObservation{Stdout: f.expectedJSON(false)}, "event", "show", "51", "--database-url", f.url, "--json")
		if f.conn.GetAutocommit() {
			t.Fatal("CLI read ended the fixture's pending writer transaction")
		}
		execBrokerSQL(t, f.conn, "COMMIT;")

		fixture.check(t, processObservation{Stdout: f.expectedJSON(true)}, "--database-url", f.url, "event", "show", "51", "--json")
		wantText := "Event: 51 run=31 seq=1 kind=interaction_opened notification=inbox message=61\n" +
			"Runtime: run=31 mode=approve-for-me status=exited\n" +
			"Interaction: 41 classification=permission_request closed_at=" + eventCLIClosedAt + " close_reason=not_visible\n"
		fixture.check(t, processObservation{Stdout: wantText}, "event", "--database-url", f.url, "show", "51")
		if got := brokerScalar(t, f.conn, "SELECT text FROM messages WHERE message_id=61"); got != f.payload {
			t.Fatal("reading historical event changed the linked message")
		}
	})
}

func TestEventCLIShowRejectsInvalidAndMissingIDs(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		f := seedEventCLI(t, fixture)
		const help = "\n\nFor more information, try '--help'.\n"
		fixture.check(t, processObservation{Status: 2,
			Stderr: "error: invalid value '0' for '<EVENT_ID>': a positive assigned ID is required" + help,
		}, "--database-url", fixture.url("missing"), "event", "show", "0")
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: Event 99 not found\n"},
			"event", "show", "99", "--database-url", f.url, "--json")
	})
}

func TestEventCLIShowRefusesCorruptHistoryAndOtherRelease(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		f := seedEventCLI(t, fixture)
		execBrokerSQL(t, f.conn, "UPDATE messages SET text=' '||text WHERE message_id=61;")
		before := brokerScalar(t, f.conn, "SELECT text FROM messages WHERE message_id=61")
		fixture.check(t, processObservation{Status: 1,
			Stderr: "Error: invalid stored value for message_id: event/message association mismatch\n",
		}, "event", "show", "51", "--database-url", f.url, "--json")
		if got := brokerScalar(t, f.conn, "SELECT text FROM messages WHERE message_id=61"); got != before {
			t.Fatal("rejecting corrupt event changed the message bytes")
		}

		execBrokerSQL(t, f.conn, "UPDATE cafleet_database SET cafleet_version='0.0.0' WHERE singleton_id=1;")
		scratch := setupFixture{sandbox: fixture.paritySandbox}
		files := setupTree(t, scratch, false)
		fixture.check(t, processObservation{Status: 1,
			Stderr: fmt.Sprintf("Error: database format is incompatible at '%s'; choose an empty database path and run 'cafleet setup'.\n", f.path),
		}, "event", "show", "51", "--database-url", f.url)
		assertSetupTree(t, setupTree(t, scratch, false), files)
	})
}
