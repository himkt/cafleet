package cli

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

const inputCLIObservedAt = "2027-01-01T00:00:01.000000+00:00"
const inputCLIEvidence = "operator <pane> & 確認\nline"

func seedInputShowCLI(t *testing.T, fixture brokerCLI) (string, *sqlite3.Conn) {
	t.Helper()
	url, conn := fixture.database(t, "input")
	seedBrokerFleet(t, conn)
	path, err := filepath.EvalSymlinks(fixture.path("input"))
	if err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("input fixture requires database device and inode")
	}
	execBrokerSQL(t, conn, fmt.Sprintf(`
INSERT INTO member_runs
  (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
   status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state,ended_at,exit_code)
SELECT 31,2,1,1,'codex',json_object('canonical_path',%[1]s,'device',%[2]d,'inode',%[3]d,'instance_id',instance_id),
       printf('%%064x',31),%[4]s,'approve-for-me','exited',3,'runner',41001,'runner-start','complete',%[5]s,0
FROM runtime_database_identity WHERE singleton_id=1;
UPDATE fleets SET deleted_at=%[5]s WHERE fleet_id=1;
UPDATE members SET status='deregistered' WHERE fleet_id=1;
`, sqlite3.Quote(path), uint64(stat.Dev), uint64(stat.Ino), sqlite3.Quote(filepath.Join(fixture.root, "runtime", "member")),
		sqlite3.Quote(inputCLIObservedAt)))
	return url, conn
}

type inputShowCLICase struct {
	id                    int
	key, kind, state      string
	storedFields          string
	disposition, jsonTail string
}

func (c inputShowCLICase) seed(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	execBrokerSQL(t, conn, fmt.Sprintf(`
INSERT INTO member_input_operations
  (input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition,evidence_ref,
   delivery_method,delivery_reason,deferred_at,defer_reason,stop_cause)
VALUES (%d,31,%s,%s,%s,%s,%s,%s,%s);
`, c.id, sqlite3.Quote(c.key), sqlite3.Quote(c.kind), sqlite3.Quote(strings.Repeat("a", 64)), sqlite3.Quote(c.state),
		sqlite3.Quote(brokerCLICreatedAt), sqlite3.Quote(inputCLIObservedAt), c.storedFields))
}

func (c inputShowCLICase) text() string {
	return fmt.Sprintf("Input: %d run=31 kind=%s state=%s disposition=%s\n", c.id, c.kind, c.state, c.disposition)
}

func (c inputShowCLICase) json() string {
	return fmt.Sprintf(`{"input":{"input_id":%d,"run_id":31,"operation_key":%q,"kind":%q,"payload_digest":%q,"state":%q,`+
		`"created_at":%q,"updated_at":%q,%s}}`+"\n", c.id, c.key, c.kind, strings.Repeat("a", 64), c.state,
		brokerCLICreatedAt, inputCLIObservedAt, c.jsonTail)
}

func TestInputCLIShowRendersHistoricalDeliveryProjections(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := seedInputShowCLI(t, fixture)
		for _, tc := range []inputShowCLICase{
			{id: 71, key: "held", kind: "prompt", state: "ready",
				storedFields: "NULL,NULL,NULL,NULL,NULL,NULL,NULL", disposition: "-",
				jsonTail: `"disposition":null,"evidence_ref":null,"delivery":{"status":"held","method":null,"reason":"zero_bytes_ready"},` +
					`"deferred_at":null,"defer_reason":null,"stop_cause":null`},
			{id: 72, key: "queued", kind: "exec", state: "ready",
				storedFields: "NULL,NULL,NULL,NULL," + sqlite3.Quote(brokerCLICreatedAt) + ",'composer_busy',NULL", disposition: "-",
				jsonTail: `"disposition":null,"evidence_ref":null,"delivery":{"status":"queued","method":null,"reason":"composer_busy"},` +
					`"deferred_at":"` + brokerCLICreatedAt + `","defer_reason":"composer_busy","stop_cause":null`},
			{id: 73, key: "uncertain", kind: "exec", state: "uncertain",
				storedFields: "NULL,NULL,'profile',NULL,NULL,NULL,'short_write'", disposition: "-",
				jsonTail: `"disposition":null,"evidence_ref":null,"delivery":{"status":"uncertain","method":"profile","reason":null},` +
					`"deferred_at":null,"defer_reason":null,"stop_cause":"short_write"`},
			{id: 74, key: "submitted", kind: "prompt", state: "settled",
				storedFields: "'submitted'," + sqlite3.Quote(inputCLIEvidence) + ",'profile',NULL,NULL,NULL,NULL", disposition: "submitted",
				jsonTail: `"disposition":"submitted","evidence_ref":"operator <pane> & 確認\nline","delivery":{"status":"submitted","method":"profile","reason":null},` +
					`"deferred_at":null,"defer_reason":null,"stop_cause":null`},
			{id: 75, key: "not-submitted with recorded reason", kind: "prompt", state: "settled",
				storedFields: "'not_submitted',NULL,NULL,'runner_lost'," + sqlite3.Quote(brokerCLICreatedAt) + ",'composer_busy',NULL",
				disposition:  "not_submitted",
				jsonTail: `"disposition":"not_submitted","evidence_ref":null,"delivery":{"status":"not_submitted","method":null,"reason":"runner_lost"},` +
					`"deferred_at":"` + brokerCLICreatedAt + `","defer_reason":"composer_busy","stop_cause":null`},
			{id: 76, key: "not-submitted with unrecorded method", kind: "prompt", state: "settled",
				storedFields: "'not_submitted',NULL,NULL,NULL,NULL,NULL,NULL", disposition: "not_submitted",
				jsonTail: `"disposition":"not_submitted","evidence_ref":null,"delivery":{"status":"not_submitted","method":null,"reason":"method_unrecorded"},` +
					`"deferred_at":null,"defer_reason":null,"stop_cause":null`},
		} {
			t.Run(tc.key, func(t *testing.T) {
				tc.seed(t, conn)
				id := fmt.Sprint(tc.id)
				scratch := setupFixture{sandbox: fixture.paritySandbox}
				before := setupTree(t, scratch, false)
				fixture.check(t, processObservation{Stdout: tc.text()}, "input", "--database-url", url, "show", id)
				fixture.check(t, processObservation{Stdout: tc.json()}, "--database-url", fixture.url("missing"), "input", "show", id, "--database-url", url, "--json")
				assertSetupTree(t, setupTree(t, scratch, false), before)
			})
		}
	})
}

func TestInputCLIShowRejectsInvalidAndMissingIDs(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, _ := seedInputShowCLI(t, fixture)
		const help = "\n\nFor more information, try '--help'.\n"
		fixture.check(t, processObservation{Status: 2,
			Stderr: "error: invalid value '0' for '<INPUT_ID>': a positive assigned ID is required" + help,
		}, "--database-url", fixture.url("missing"), "input", "show", "0")
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: Input 99 not found\n"},
			"input", "show", "99", "--database-url", url, "--json")
	})
}

func TestInputCLIShowRejectsCorruptReceipts(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := seedInputShowCLI(t, fixture)
		const invalidStored = "Error: invalid stored value for "
		for _, tc := range []struct {
			name, corrupt, fieldAndReason string
		}{
			{"unknown state", `
PRAGMA ignore_check_constraints=ON;
UPDATE member_input_operations SET state='future_state' WHERE input_id=71;
PRAGMA ignore_check_constraints=OFF;
`, "member_input_operations.state: future_state"},
			{"ready input with selected method",
				"UPDATE member_input_operations SET delivery_method='profile' WHERE input_id=71;",
				"member_input_operations.delivery_method: a ready input has no selected method"},
		} {
			t.Run(tc.name, func(t *testing.T) {
				execBrokerSQL(t, conn, "DELETE FROM member_input_operations WHERE input_id=71;")
				row := inputShowCLICase{id: 71, key: "corrupt", kind: "prompt", state: "ready",
					storedFields: "NULL,NULL,NULL,NULL,NULL,NULL,NULL"}
				row.seed(t, conn)
				execBrokerSQL(t, conn, tc.corrupt)
				scratch := setupFixture{sandbox: fixture.paritySandbox}
				before := setupTree(t, scratch, false)
				fixture.check(t, processObservation{Status: 1, Stderr: invalidStored + tc.fieldAndReason + "\n"},
					"input", "show", "71", "--database-url", url, "--json")
				assertSetupTree(t, setupTree(t, scratch, false), before)
			})
		}
	})
}
