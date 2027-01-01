package broker

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestPersistRunnerDiagnosticsDeduplicatesBySourceAndReportsDrops(t *testing.T) {
	conn, path := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	initial := []RunnerDiagnosticEntry{
		diagnosticEntry("event_writer", "busy", 1, 2, 1),
		diagnosticEntry("observation", "busy", 1, 3, 2),
	}
	persistDiagnosticEntries(t, conn, owner, initial, 0, 3)
	repeat := diagnosticEntry("event_writer", "busy", 10, 12, 3)
	persistDiagnosticEntries(t, conn, owner, []RunnerDiagnosticEntry{repeat}, 3, 13)
	reader := eventOpen(t, path)
	assertLatestDiagnostics(t, reader, owner.RunID, []RunnerDiagnosticEntry{
		diagnosticEntry("event_writer", "diagnostic buffer overflow: 3 entries dropped", 13, 13, 1),
		diagnosticEntry("event_writer", "busy", 1, 12, 4),
		diagnosticEntry("observation", "busy", 1, 3, 2),
	})

	persistDiagnosticEntries(t, conn, owner, nil, 3, 14)
	assertLatestDiagnostics(t, reader, owner.RunID, []RunnerDiagnosticEntry{
		diagnosticEntry("event_writer", "diagnostic buffer overflow: 3 entries dropped", 13, 14, 2),
		diagnosticEntry("event_writer", "busy", 1, 12, 4),
		diagnosticEntry("observation", "busy", 1, 3, 2),
	})
}

func TestPersistRunnerDiagnosticsPrunesAndReadsEachRunByRecency(t *testing.T) {
	conn, path := eventFixture(t)
	owner, other := diagnosticRunOwner(t, conn, 31), diagnosticRunOwner(t, conn, 32)
	old := []RunnerDiagnosticEntry{diagnosticEntry("event_writer", "busy", 1, 1, 1)}
	for _, run := range []RunOwner{owner, other} {
		persistDiagnosticEntries(t, conn, run, old, 0, 1)
	}
	tied := func(index int) RunnerDiagnosticEntry {
		return diagnosticEntry("event_writer", fmt.Sprintf("row %d", index), 2, 2, 1)
	}
	batch := make([]RunnerDiagnosticEntry, 0, 257)
	for index := range 256 {
		batch = append(batch, tied(index))
	}
	batch = append(batch, diagnosticEntry("event_writer", "busy", 3, 3, 1))
	persistDiagnosticEntries(t, conn, owner, batch, 0, 3)

	reader := eventOpen(t, path)
	assertLatestDiagnostics(t, reader, other.RunID, old)
	assertLatestDiagnostics(t, reader, owner.RunID, []RunnerDiagnosticEntry{
		diagnosticEntry("event_writer", "busy", 1, 3, 2), tied(255), tied(254), tied(253), tied(252),
	})
	if count := messageTestCount(t, reader, `SELECT count(*) FROM member_runner_diagnostics WHERE run_id=31`); count != 256 {
		t.Fatalf("retained diagnostics = %d, want 256", count)
	}
	if count := messageTestCount(t, reader, `SELECT count(*) FROM member_runner_diagnostics WHERE run_id=31 AND message='row 0'`); count != 0 {
		t.Fatalf("oldest tied diagnostic was retained")
	}
}

func TestPersistRunnerDiagnosticsFencesStaleOwnerAndDatabase(t *testing.T) {
	for _, test := range []struct{ name, change string }{
		{"owner epoch", `UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=31;`},
		{"owner kind", `UPDATE member_runs SET owner_kind='reconciler' WHERE run_id=31;`},
		{"owner PID", `UPDATE member_runs SET owner_pid=owner_pid+1 WHERE run_id=31;`},
		{"owner process generation", `UPDATE member_runs SET owner_start_identity='replacement-start' WHERE run_id=31;`},
		{"historical Director", `UPDATE fleets SET director_member_id=13 WHERE fleet_id=1;`},
		{"durable database identity", `UPDATE runtime_database_identity SET instance_id=
			(CASE substr(instance_id,1,1) WHEN 'a' THEN 'b' ELSE 'a' END) || substr(instance_id,2);`},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, path := eventFixture(t)
			owner := diagnosticRunOwner(t, conn, 31)
			initial := []RunnerDiagnosticEntry{diagnosticEntry("event_writer", "before fence", 1, 1, 1)}
			persistDiagnosticEntries(t, conn, owner, initial, 0, 1)
			peer := eventOpen(t, path)
			eventExec(t, peer, test.change)
			if err := PersistRunnerDiagnostics(conn, owner, initial, 3, diagnosticTime(2)); err == nil {
				t.Fatal("stale owner updated diagnostics")
			}
			assertLatestDiagnostics(t, peer, owner.RunID, initial)
		})
	}
	t.Run("byte-identical database copy", func(t *testing.T) {
		conn, path := eventFixture(t)
		owner := diagnosticRunOwner(t, conn, 31)
		initial := []RunnerDiagnosticEntry{diagnosticEntry("event_writer", "before copy", 1, 1, 1)}
		persistDiagnosticEntries(t, conn, owner, initial, 0, 1)
		contents, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		copyPath := filepath.Join(t.TempDir(), "copied.db")
		if err := os.WriteFile(copyPath, contents, 0o600); err != nil {
			t.Fatal(err)
		}
		copied := eventOpen(t, copyPath)
		if err := PersistRunnerDiagnostics(copied, owner, initial, 3, diagnosticTime(2)); err == nil {
			t.Fatal("copied database granted the original file's write authority")
		}
		assertLatestDiagnostics(t, copied, owner.RunID, initial)
		assertLatestDiagnostics(t, conn, owner.RunID, initial)
	})
}

func TestPersistRunnerDiagnosticsRetainsFinalOwnerDiagnostics(t *testing.T) {
	conn, path := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	eventExec(t, conn, `UPDATE member_runs SET status='exited' WHERE run_id=31;
		UPDATE members SET status='deregistered' WHERE member_id=12;
		UPDATE fleets SET deleted_at=created_at WHERE fleet_id=1;`)
	final := []RunnerDiagnosticEntry{diagnosticEntry("shutdown", "final diagnostic", 1, 1, 1)}
	persistDiagnosticEntries(t, conn, owner, final, 0, 1)
	assertLatestDiagnostics(t, eventOpen(t, path), owner.RunID, final)
}

func TestPersistRunnerDiagnosticsRollsBackBatchAtMessageByteLimit(t *testing.T) {
	conn, path := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	full := strings.Repeat("é", 256)
	initial := []RunnerDiagnosticEntry{diagnosticEntry("event_writer", full, 1, 1, 1)}
	persistDiagnosticEntries(t, conn, owner, initial, 0, 1)
	batch := []RunnerDiagnosticEntry{
		diagnosticEntry("event_writer", full, 2, 2, 3),
		diagnosticEntry("observation", full+"x", 2, 2, 1),
	}
	if err := PersistRunnerDiagnostics(conn, owner, batch, 5, diagnosticTime(2)); err == nil {
		t.Fatal("diagnostic exceeding 512 UTF-8 bytes was persisted")
	}
	reader := eventOpen(t, path)
	assertLatestDiagnostics(t, reader, owner.RunID, initial)
	persistDiagnosticEntries(t, conn, owner, batch[:1], 0, 2)
	assertLatestDiagnostics(t, reader, owner.RunID, []RunnerDiagnosticEntry{diagnosticEntry("event_writer", full, 1, 2, 4)})
}

func TestLatestRunnerDiagnosticsRejectsCorruptIDOutsideReadWindow(t *testing.T) {
	conn, _ := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	assertLatestDiagnostics(t, conn, owner.RunID, nil)
	assertLatestDiagnostics(t, conn, 999, nil)
	var latest []RunnerDiagnosticEntry
	for index := 1; index <= 5; index++ {
		latest = append(latest, diagnosticEntry("observation", fmt.Sprintf("newer %d", index), index, index, 1))
	}
	persistDiagnosticEntries(t, conn, owner, latest, 0, 5)
	slices.Reverse(latest)
	eventExec(t, conn, `INSERT INTO member_runner_diagnostics(diagnostic_id,run_id,source,message,first_at,last_at,count)
		VALUES (0,32,'observation','invalid old id','2026-11-21T12:00:00.000000+00:00','2026-11-21T12:00:00.000000+00:00',1);`)
	assertLatestDiagnostics(t, conn, owner.RunID, latest)
	eventExec(t, conn, `UPDATE member_runner_diagnostics SET run_id=31 WHERE diagnostic_id=0;`)
	if got, err := LatestRunnerDiagnostics(conn, owner.RunID); err == nil || len(got) != 0 {
		t.Fatalf("lookup with a malformed older ID returned %v, %v", got, err)
	}
}

func diagnosticRunOwner(t *testing.T, conn *sqlite3.Conn, runID int64) RunOwner {
	t.Helper()
	run, err := GetRun(conn, runID)
	if err != nil {
		t.Fatal(err)
	}
	return RunOwner{
		RunID: run.RunID, OwnerEpoch: run.OwnerEpoch, OwnerKind: run.OwnerKind,
		OwnerPID: run.OwnerPID, OwnerStartIdentity: run.OwnerStartIdentity, DatabaseIdentityJSON: run.DatabaseIdentityJSON,
	}
}

func persistDiagnosticEntries(t *testing.T, conn *sqlite3.Conn, owner RunOwner, entries []RunnerDiagnosticEntry, dropped uint64, at int) {
	t.Helper()
	if err := PersistRunnerDiagnostics(conn, owner, entries, dropped, diagnosticTime(at)); err != nil {
		t.Fatal(err)
	}
	if !conn.GetAutocommit() {
		t.Fatal("diagnostic persistence left a transaction open")
	}
}

func assertLatestDiagnostics(t *testing.T, conn *sqlite3.Conn, runID int64, want []RunnerDiagnosticEntry) {
	t.Helper()
	if got, err := LatestRunnerDiagnostics(conn, runID); err != nil || !slices.Equal(got, want) {
		t.Fatalf("latest diagnostics for run %d = %+v, %v; want %+v", runID, got, err, want)
	}
}

func diagnosticEntry(source RunnerDiagnosticSource, message string, first, last int, count int64) RunnerDiagnosticEntry {
	return RunnerDiagnosticEntry{Source: source, Message: message, FirstAt: diagnosticTime(first), LastAt: diagnosticTime(last), Count: count}
}

func diagnosticTime(seconds int) string {
	return fmt.Sprintf("2026-11-21T12:%02d:%02d.000000+00:00", seconds/60, seconds%60)
}
