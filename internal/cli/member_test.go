package cli

import (
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

const memberCLIActivityAt = "9999-12-31T23:59:59.000000+00:00"

const memberCLIDirectorPlacement = `{"backend":"tmux","mux_session":"fixture","mux_window_id":"@1","mux_window_name":"main","window_ordinal":0,"column_side":"left","mux_pane_id":"%1","coding_agent":"codex","created_at":"` + brokerCLICreatedAt + `"}`
const memberCLIWorkerPlacement = `{"backend":"tmux","mux_session":"fixture","mux_window_id":"@2","mux_window_name":"line\nbreak","window_ordinal":1,"column_side":"right","mux_pane_id":"%2","coding_agent":"claude","created_at":"` + brokerCLICreatedAt + `"}`
const memberCLIPendingPlacement = `{"backend":"tmux","mux_session":"fixture","mux_window_id":null,"mux_window_name":null,"window_ordinal":2,"column_side":"left","mux_pane_id":null,"coding_agent":"opencode","created_at":"` + brokerCLICreatedAt + `"}`

func seedMemberCLI(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	seedBrokerFleet(t, conn)
	execBrokerSQL(t, conn, fmt.Sprintf(`
UPDATE members SET name='worker', description='review <dispatch> & finish' WHERE member_id=2;
INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
  (4,1,'inactive','deregistered',%[1]s), (3,1,'pending','active',%[1]s);
INSERT INTO member_placements
  (member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent) VALUES
  (4,'fixture','@3','inactive',2,'right','%%4','tmux','/fixture/mux.sock','claude'),
  (3,'fixture',NULL,NULL,2,'left',NULL,'tmux','/fixture/mux.sock','opencode'),
  (2,'fixture','@2','line'||char(10)||'break',1,'right','%%2','tmux','/fixture/mux.sock','claude'),
  (1,'fixture','@1','main',0,'left','%%1','tmux','/fixture/mux.sock','codex');
INSERT INTO messages(from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
VALUES (1,2,%[2]s,'queued',%[2]s,'queued activity');
`, sqlite3.Quote(brokerCLICreatedAt), sqlite3.Quote(memberCLIActivityAt)))
}

func seedMemberCLIRuns(t *testing.T, fixture brokerCLI, conn *sqlite3.Conn) {
	t.Helper()
	path, err := filepath.EvalSymlinks(fixture.path("members"))
	if err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("member fixture requires database device and inode")
	}
	execBrokerSQL(t, conn, fmt.Sprintf(`
INSERT INTO member_runs
  (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
   status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state,runner_pid,runner_start_identity,
   child_pid,child_start_identity,started_at,last_health_at,ended_at,exit_code)
SELECT runs.id,2,1,1,'claude',
       json_object('canonical_path',%[1]s,'device',%[2]d,'inode',%[3]d,'instance_id',identity.instance_id),
       printf('%%064x',runs.id),%[4]s,'auto',runs.status,3,'runner',41001,'runner-start',
       'complete',41001,'runner-start',41002,'child-start',%[5]s,%[6]s,%[6]s,runs.exit_code
FROM runtime_database_identity AS identity
CROSS JOIN (SELECT 7 AS id,'failed' AS status,1 AS exit_code UNION ALL SELECT 8,'exited',0) AS runs
WHERE identity.singleton_id=1;
INSERT INTO member_input_operations
  (input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition) VALUES
  (11,8,'settled','prompt',printf('%%064x',1),'settled',%[5]s,%[6]s,'submitted'),
  (13,8,'uncertain','exec',printf('%%064x',2),'uncertain',%[5]s,%[6]s,NULL);
INSERT INTO member_runner_diagnostics (diagnostic_id,run_id,source,message,first_at,last_at,count) VALUES
  (1,8,'observation','earlier diagnostic',%[5]s,%[6]s,2),
  (2,8,'shutdown','child drained <eof>',%[6]s,%[6]s,1),
  (3,7,'shutdown','old run only',%[6]s,%[6]s,5);
`, sqlite3.Quote(path), uint64(stat.Dev), uint64(stat.Ino), sqlite3.Quote(filepath.Join(fixture.root, "runtime", "member")),
		sqlite3.Quote(brokerCLICreatedAt), sqlite3.Quote(brokerCLIDeletedAt)))
}

func TestMemberCLIListRendersActiveRoster(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		database, conn := fixture.database(t, "members")
		seedMemberCLI(t, conn)
		header := "3 members:\n  member_id  name           kind      backend   window         pane_id  idle\n"
		const row = "  %-9d  %-13s  %-8s  %-8s  %-13s  %-7s  %s\n"
		text := header +
			fmt.Sprintf(row, 1, "director", "director", "codex", "main", "%1", "0s") +
			fmt.Sprintf(row, 2, "worker", "member", "claude", `"line\nbreak"`, "%2", "0s") +
			fmt.Sprintf(row, 3, "pending", "member", "opencode", "(pending)", "(pending)", "-")
		json := `[{"member_id":1,"name":"director","kind":"director","placement":` + memberCLIDirectorPlacement +
			`,"last_sent":"` + memberCLIActivityAt + `","last_recv":null,"idle":0},` +
			`{"member_id":2,"name":"worker","kind":"member","placement":` + memberCLIWorkerPlacement +
			`,"last_sent":null,"last_recv":"` + memberCLIActivityAt + `","idle":0},` +
			`{"member_id":3,"name":"pending","kind":"member","placement":` + memberCLIPendingPlacement +
			`,"last_sent":null,"last_recv":null,"idle":null}]` + "\n"
		fixture.check(t, processObservation{Stdout: text}, "--database-url", database, "member", "list", "1")
		fixture.check(t, processObservation{Stdout: json}, "member", "--database-url", database, "list", "1", "--json")
	})
}

func TestMemberCLIShowRendersPersistedRuntimeWithoutLiveProbe(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		database, conn := fixture.database(t, "members")
		seedMemberCLI(t, conn)
		seedMemberCLIRuns(t, fixture, conn)
		directorJSON := `{"member_id":1,"name":"director","description":"","status":"active","registered_at":"` + brokerCLICreatedAt +
			`","kind":"director","placement":` + memberCLIDirectorPlacement + `,"runtime":null,"message_delivery":null}` + "\n"
		workerJSON := `{"member_id":2,"name":"worker","description":"review <dispatch> & finish","status":"active","registered_at":"` + brokerCLICreatedAt +
			`","kind":"member","placement":` + memberCLIWorkerPlacement +
			`,"runtime":{"run_id":8,"resolved_mode":"auto","status":"exited","owner_epoch":3,"last_health_at":"` + brokerCLIDeletedAt +
			`","coverage":"tested","current_interaction_id":null,"unresolved_input_ids":[13],"owner_kind":"runner","owner_pid":41001,` +
			`"owner_start_identity":"runner-start","runner_pid":41001,"runner_start_identity":"runner-start","child_pid":41002,"child_start_identity":"child-start",` +
			`"observation_probe":"skipped","observation":null,"observation_error":null,"diagnostics":[` +
			`{"source":"shutdown","message":"child drained <eof>","first_at":"` + brokerCLIDeletedAt + `","last_at":"` + brokerCLIDeletedAt + `","count":1},` +
			`{"source":"observation","message":"earlier diagnostic","first_at":"` + brokerCLICreatedAt + `","last_at":"` + brokerCLIDeletedAt + `","count":2}]},` +
			`"message_delivery":null}` + "\n"
		fixture.check(t, processObservation{Stdout: "1 director window=main\n"}, "member", "show", "--database-url", database, "1")
		fixture.check(t, processObservation{Stdout: directorJSON}, "member", "show", "1", "--json", "--database-url", database)
		fixture.check(t, processObservation{Stdout: "2 worker window=\"line\\nbreak\"\nRuntime: run=8 mode=auto status=exited observation=-\n"},
			"member", "show", "2", "--database-url", database)
		fixture.check(t, processObservation{Stdout: workerJSON}, "--database-url", fixture.url("missing"), "member", "show", "2", "--database-url", database, "--json")
	})
}

func TestMemberCLIRejectsMissingAndInvalidIDs(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		database, conn := fixture.database(t, "members")
		seedMemberCLI(t, conn)
		const help = "\n\nFor more information, try '--help'.\n"
		wantMissingID := processObservation{Status: 2,
			Stderr: "error: the following required arguments were not provided: <MEMBER_ID>\n\nUsage: cafleet member show <MEMBER_ID>" + help}
		for _, tc := range []struct {
			name string
			args []string
			want processObservation
		}{
			{"missing member", []string{"show", "99", "--json"}, processObservation{Status: 1, Stderr: "Error: Member 99 not found\n"}},
			{"inactive member", []string{"show", "4"}, processObservation{Status: 1, Stderr: "Error: Member 4 not found\n"}},
			{"missing fleet", []string{"list", "99"}, processObservation{Status: 1, Stderr: "Error: fleet '99' not found.\n"}},
			{"omitted member ID", []string{"show"}, wantMissingID},
			{"invalid fleet ID", []string{"list", "nope"}, processObservation{Status: 2,
				Stderr: "error: invalid value 'nope' for '<FLEET_ID>': invalid digit found in string" + help}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, tc.want, append([]string{"--database-url", database, "member"}, tc.args...)...)
			})
		}
		for _, tc := range []struct {
			name string
			args []string
		}{
			{"omitted member ID precedes repeated root database flag",
				[]string{"--database-url", database, "--database-url", database, "member", "show"}},
			{"omitted member ID precedes repeated group database flag",
				[]string{"member", "--database-url", database, "--database-url", database, "show"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, wantMissingID, tc.args...)
			})
		}
	})
}
