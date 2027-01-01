package broker

import (
	"fmt"
	"reflect"
	"testing"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestGetRunPreservesRecordedOwnerAndNullableFields(t *testing.T) {
	conn, _ := eventFixture(t)
	eventExec(t, conn, `UPDATE member_runs SET requested_mode='auto', runner_pid=41,
		runner_start_identity='runner-generation', child_pid=42, child_start_identity='child-generation',
		runtime_dir_identity_json='{"inode":7}', run_lock_identity_json='{"inode":9}',
		cleanup_diagnostics_json='["retained diagnostic"]', recovery_origin_status='degraded',
		exit_code=0 WHERE run_id=31`)
	got, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	if got.RunID != 31 || got.MemberID != 12 || got.FleetID != 1 || got.DirectorMemberID != 11 ||
		got.Backend != "codex" || got.Status != "running" || got.CleanupState != "incomplete" ||
		got.ResolvedMode != "on-request" || got.OwnerEpoch != 2 || got.OwnerKind != "runner" ||
		got.OwnerPID != 1 || got.OwnerStartIdentity != "fixture-start" {
		t.Fatalf("run identity and owner = %+v; want the stored runner for member 12", got)
	}
	assertRunValue(t, "requested mode", got.RequestedMode, "auto")
	assertRunValue(t, "native version", got.NativeVersion, "0.177.3")
	assertRunValue(t, "runner PID", got.RunnerPID, int64(41))
	assertRunValue(t, "runner start identity", got.RunnerStartIdentity, "runner-generation")
	assertRunValue(t, "child PID", got.ChildPID, int64(42))
	assertRunValue(t, "child start identity", got.ChildStartIdentity, "child-generation")
	assertRunValue(t, "exit code", got.ExitCode, int64(0))
	assertRunValue(t, "recovery origin", got.RecoveryOriginStatus, RunStatus("degraded"))
	if got.StartedAt != nil || got.LastHealthAt != nil || got.EndedAt != nil {
		t.Fatalf("absent timestamps were populated: %+v", got)
	}
	if string(got.RuntimeDirIdentityJSON) != `{"inode":7}` || string(got.RunLockIdentityJSON) != `{"inode":9}` ||
		string(got.CleanupDiagnosticsJSON) != `["retained diagnostic"]` {
		t.Fatalf("run JSON fields = %s, %s, %s", got.RuntimeDirIdentityJSON, got.RunLockIdentityJSON, got.CleanupDiagnosticsJSON)
	}
	if err := got.DatabaseIdentity.CheckFile(conn); err != nil {
		t.Fatalf("recorded database identity does not identify the fixture: %v", err)
	}
	recorded, err := storage.DecodeIdentity(got.DatabaseIdentityJSON)
	if err != nil || !recorded.Same(got.DatabaseIdentity) {
		t.Fatalf("recorded JSON identity = %q, %v; want the decoded run identity", got.DatabaseIdentityJSON, err)
	}
	other, err := GetRun(conn, 32)
	if err != nil || other.RequestedMode != nil || other.RunnerPID != nil || other.ChildPID != nil ||
		other.ExitCode != nil || other.RuntimeDirIdentityJSON != nil || other.RunLockIdentityJSON != nil ||
		other.CleanupDiagnosticsJSON != nil || other.RecoveryOriginStatus != nil {
		t.Fatalf("run with SQL NULL fields = %+v, %v; want nil optionals", other, err)
	}
}

func assertRunValue[T comparable](t *testing.T, name string, got *T, want T) {
	t.Helper()
	if got == nil {
		t.Fatalf("%s = NULL; want %v", name, want)
	}
	if *got != want {
		t.Fatalf("%s = %v; want %v", name, *got, want)
	}
}

func TestGetRunReportsMissingAndInvalidStoredRows(t *testing.T) {
	conn, _ := eventFixture(t)
	_, err := GetRun(conn, 99)
	fleetCheckError(t, err, "Run 99 not found")
	for _, tc := range []struct{ name, change, want string }{
		{"unknown status", "status='unknown'", "invalid stored value for member_runs.status: unknown"},
		{"noninteger nullable PID", "child_pid=42.5", "database error: Invalid column type Real at index: 21, name: child_pid"},
		{"optional JSON has wrong shape", "cleanup_diagnostics_json='{}'", "invalid stored value for cleanup_diagnostics_json: invalid JSON shape"},
		{"database path is relative", "database_identity_json=json_set(database_identity_json,'$.canonical_path','relative')", "invalid stored value for database_identity_json: absolute canonical path required"},
		{"missing filesystem identity", "database_identity_json=json_remove(database_identity_json,'$.inode')", "invalid stored value for database_identity_json: filesystem identity required"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			data, _ := eventFixture(t)
			eventExec(t, data, "PRAGMA ignore_check_constraints=ON; UPDATE member_runs SET "+tc.change+" WHERE run_id=31; PRAGMA ignore_check_constraints=OFF")
			_, err := GetRun(data, 31)
			fleetCheckError(t, err, tc.want)
		})
	}
}

func TestRunSnapshotSelectsOpenInteractionAndUnresolvedInputs(t *testing.T) {
	conn, _ := eventFixture(t)
	eventExec(t, conn, `
		INSERT INTO member_interactions(interaction_id, run_id, episode_seq, classification, opened_at, evidence_json, closed_at, close_reason)
		VALUES (40,31,2,'question','fixture','{}','fixture','not_visible'), (99,32,1,'question','fixture','{}',NULL,NULL);
		INSERT INTO member_input_operations(input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at,
			delivery_method,deferred_at,defer_reason,disposition)
		SELECT id,run,printf('prompt:%d',id),'prompt',printf('%064x',id),state,'fixture','fixture',method,deferred,reason,outcome
		FROM (
			SELECT 19 AS id,31 AS run,'uncertain' AS state,'profile' AS method,NULL AS deferred,NULL AS reason,NULL AS outcome
			UNION ALL SELECT 17,31,'ready',NULL,'fixture','earlier_input',NULL
			UNION ALL SELECT 13,31,'accepted','profile',NULL,NULL,NULL
			UNION ALL SELECT 15,31,'in_progress','profile',NULL,NULL,NULL
			UNION ALL SELECT 14,31,'ready',NULL,NULL,NULL,NULL
			UNION ALL SELECT 18,31,'settled','profile',NULL,NULL,'abandoned_uncertain'
			UNION ALL SELECT 20,32,'uncertain','profile',NULL,NULL,NULL
		);`)
	tx := conn.Begin()
	t.Cleanup(func() {
		if err := tx.Rollback(); err != nil {
			t.Error(err)
		}
	})
	got, err := GetRuntimeSnapshot(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	assertRunValue(t, "current interaction", got.CurrentInteractionID, int64(41))
	want := []int64{13, 15, 17, 19}
	if got.Run.RunID != 31 || !reflect.DeepEqual(got.UnresolvedInputIDs, want) {
		t.Fatalf("snapshot run %d, unresolved inputs %v; want run 31 with %v", got.Run.RunID, got.UnresolvedInputIDs, want)
	}
	if conn.GetAutocommit() {
		t.Fatal("snapshot ended the caller's read transaction")
	}
}

func TestMemberRuntimeReturnsLatestHistoricalRunOrNoRun(t *testing.T) {
	conn, _ := eventFixture(t)
	eventExec(t, conn, "UPDATE member_runs SET status='exited' WHERE run_id=31; UPDATE members SET status='deregistered' WHERE member_id=12")
	addRun(t, conn, 43, 12, "lost")
	got, err := MemberRuntime(conn, 12)
	if err != nil || got == nil || got.Run.RunID != 43 || got.Run.Status != "lost" || got.CurrentInteractionID != nil ||
		got.UnresolvedInputIDs == nil || len(got.UnresolvedInputIDs) != 0 {
		t.Fatalf("member runtime = %+v, %v; want newest terminal run with empty snapshot", got, err)
	}
	if none, err := MemberRuntime(conn, 11); err != nil || none != nil {
		t.Fatalf("runtime for member without runs = %+v, %v; want nil, nil", none, err)
	}
}

func TestLiveMemberRunsSelectsLatestOrdinaryActiveRunsInMemberOrder(t *testing.T) {
	conn, _ := eventFixture(t)
	eventExec(t, conn, `
		UPDATE member_runs SET status='exited' WHERE run_id=31;
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
			(14,1,'Terminal','active','fixture'), (15,1,'Inactive','deregistered','fixture'),
			(16,1,'Without a run','active','fixture');`)
	addRun(t, conn, 40, 12, "recovering")
	addRun(t, conn, 33, 14, "running")
	addRun(t, conn, 50, 14, "failed")
	addRun(t, conn, 51, 15, "running")
	addRun(t, conn, 52, 11, "running")
	got, err := LiveMemberRuns(conn)
	if err != nil || len(got) != 2 || got[0].RunID != 40 || got[1].RunID != 32 {
		t.Fatalf("live runs = %+v, %v; want run IDs 40 and 32 in member order", got, err)
	}
	eventExec(t, conn, "UPDATE member_runs SET database_identity_json='{}' WHERE run_id=50")
	if _, err := LiveMemberRuns(conn); err == nil {
		t.Fatal("live selection skipped validation of the latest terminal run")
	}
}

func addRun(t *testing.T, conn *sqlite3.Conn, id, memberID int64, status string) {
	t.Helper()
	eventExec(t, conn, fmt.Sprintf(`INSERT INTO member_runs
		(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
		status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
		SELECT %d,%d,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
		%s,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state FROM member_runs WHERE run_id=31`,
		id, memberID, sqlite3.Quote(status)))
}
