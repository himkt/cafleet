package lifecycle

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestRegisterPendingRunCommitsMemberPlacementAndReservedRunTogether(t *testing.T) {
	conn, path, spec, settings := pendingFixture(t)
	pendingExec(t, conn, "INSERT INTO sqlite_sequence(name,seq) VALUES('member_runs',40)")
	reader := pendingOpen(t, path)

	first, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if err != nil || first == nil {
		t.Fatalf("registration = %+v, %v; want a committed run", first, err)
	}
	if first.Run.RunID != 41 {
		t.Fatalf("run ID = %d; want next sequence ID 41", first.Run.RunID)
	}
	pendingCheckSnapshot(t, reader, pendingSnapshot{members: 2, placements: 2, runs: 1, ordinal: 5, sequence: 41})
	pendingCheckCommitted(t, reader, first, spec, settings)

	spec.Name = "second worker"
	spec.AdvancesWindowOrdinalFrom = nil
	settings.LaunchNonce = strings.Repeat("b", 64)
	settings.RequestedMode = nil
	settings.NativeVersion = nil
	second, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if err != nil || second == nil {
		t.Fatalf("registration in existing window = %+v, %v; want a committed run", second, err)
	}
	if second.Run.RunID != 42 || second.Member.MemberID == first.Member.MemberID {
		t.Fatalf("second registration = %+v; want run 42 with a distinct member", second)
	}
	pendingCheckSnapshot(t, reader, pendingSnapshot{members: 3, placements: 3, runs: 2, ordinal: 5, sequence: 42})
	pendingCheckCommitted(t, reader, second, spec, settings)
}

func TestRegisterPendingRunRollsBackBeforeCommit(t *testing.T) {
	for _, tc := range []struct {
		name, prepare, want string
	}{
		{"stale window ordinal", "UPDATE fleets SET last_window_ordinal=6", "fleet 1 window ordinal changed under the layout lock"},
		{"run insert refused", `CREATE TRIGGER reject_pending_run BEFORE INSERT ON member_runs
			BEGIN SELECT RAISE(ABORT,'pending run insert refused'); END`, "pending run insert refused"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, path, spec, settings := pendingFixture(t)
			reader := pendingOpen(t, path)
			pendingExec(t, conn, tc.prepare)
			before := pendingReadSnapshot(t, reader)

			got, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
			pendingCheckRefusal(t, conn, got, err, tc.want)
			pendingCheckSnapshot(t, reader, before)

			pendingExec(t, conn, "DROP TRIGGER IF EXISTS reject_pending_run; UPDATE fleets SET last_window_ordinal=4")
			retried, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
			if err != nil || retried == nil || retried.Run.RunID != 1 || retried.Member.MemberID != 2 {
				t.Fatalf("retry = %+v, %v; want first run and member 2", retried, err)
			}
		})
	}
}

func TestRegisterPendingRunRefusesAnotherDatabaseIdentity(t *testing.T) {
	conn, path, spec, settings := pendingFixture(t)
	reader := pendingOpen(t, path)
	otherPath := filepath.Join(filepath.Dir(path), "other.db")
	if _, err := storage.Prepare(otherPath); err != nil {
		t.Fatal(err)
	}
	other := pendingOpen(t, otherPath)
	identity, err := storage.ReadIdentity(other)
	if err != nil {
		t.Fatal(err)
	}
	settings.DatabaseIdentity = identity
	before := pendingReadSnapshot(t, reader)
	got, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	pendingCheckRefusal(t, conn, got, err, "runtime database identity changed")
	pendingCheckSnapshot(t, reader, before)
}

func TestRegisterPendingRunRollsBackWhenArtifactPathsExceedSocketLimit(t *testing.T) {
	path := filepath.Join(pendingRoot(t), strings.Repeat("n", 100), "fleet.db")
	if err := os.Mkdir(filepath.Dir(path), 0700); err != nil {
		t.Fatal(err)
	}
	conn, spec, settings := pendingRegistry(t, path)
	reader := pendingOpen(t, path)
	before := pendingReadSnapshot(t, reader)
	got, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	pendingCheckRefusal(t, conn, got, err, "complete runtime socket path exceeds platform limit")
	pendingCheckSnapshot(t, reader, before)
}

func TestRegisterPendingRunRollsBackWhenSQLiteAssignsAnotherID(t *testing.T) {
	conn, path, spec, settings := pendingFixture(t)
	first, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if err != nil || first == nil || first.Run.RunID != 1 {
		t.Fatalf("first registration = %+v, %v; want run 1", first, err)
	}
	pendingExec(t, conn, "UPDATE sqlite_sequence SET seq=0 WHERE name='member_runs'")
	reader := pendingOpen(t, path)
	before := pendingReadSnapshot(t, reader)
	spec.Name = "second worker"
	spec.AdvancesWindowOrdinalFrom = new(int64(5))
	spec.Placement.WindowOrdinal = 6
	settings.LaunchNonce = strings.Repeat("b", 64)

	got, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	pendingCheckRefusal(t, conn, got, err, "atomic run allocation changed its reserved ID")
	pendingCheckSnapshot(t, reader, before)
	saved, err := broker.GetRun(reader, 1)
	if err != nil || !reflect.DeepEqual(saved, first.Run) {
		t.Fatalf("previous run = %+v, %v; want %+v", saved, err, first.Run)
	}
}

func TestRegisterPendingRunDoesNotReturnRegistrationWhenCommitIsDenied(t *testing.T) {
	conn, path, spec, settings := pendingFixture(t)
	reader := pendingOpen(t, path)
	before := pendingReadSnapshot(t, reader)
	if err := conn.SetAuthorizer(func(action sqlite3.AuthorizerActionCode, arg, _, _, _ string) sqlite3.AuthorizerReturnCode {
		if action == sqlite3.AUTH_TRANSACTION && arg == "COMMIT" {
			return sqlite3.AUTH_DENY
		}
		return sqlite3.AUTH_OK
	}); err != nil {
		t.Fatal(err)
	}
	got, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if clearErr := conn.SetAuthorizer(nil); clearErr != nil {
		t.Fatal(clearErr)
	}
	pendingCheckRefusal(t, conn, got, err, "not authorized")
	pendingCheckSnapshot(t, reader, before)
}

func TestRegisterPendingRunReturnsWithinBudgetOnWriteLockContention(t *testing.T) {
	conn, path, spec, settings := pendingFixture(t)
	locker := pendingOpen(t, path)
	before := pendingReadSnapshot(t, locker)
	pendingExec(t, locker, "BEGIN IMMEDIATE")
	parent, cancel := context.WithCancel(t.Context())
	defer cancel()
	conn.SetInterrupt(parent)

	expired, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(-time.Second))
	pendingCheckRefusal(t, conn, expired, err, "deadline")

	start := time.Now()
	got, err := RegisterPendingRun(conn, spec, settings, start.Add(150*time.Millisecond))
	elapsed := time.Since(start)
	pendingExec(t, locker, "ROLLBACK")
	pendingCheckRefusal(t, conn, got, err, "")
	if !errors.Is(err, sqlite3.BUSY) && !errors.Is(err, context.DeadlineExceeded) &&
		!strings.Contains(err.Error(), "deadline") && !strings.Contains(err.Error(), "database is locked") {
		t.Fatalf("contended registration error = %v; want SQLite busy or a deadline error", err)
	}
	if elapsed < 120*time.Millisecond || elapsed > 3*time.Second {
		t.Fatalf("contended registration elapsed = %s; want the 150 ms budget", elapsed)
	}
	if conn.GetInterrupt() != parent {
		t.Fatal("registration changed the caller's interrupt context")
	}
	pendingCheckSnapshot(t, locker, before)
}

func pendingCheckCommitted(t *testing.T, reader *sqlite3.Conn, result *PendingRegistration, spec PendingMemberSpec, settings RunSettings) {
	t.Helper()
	member, err := broker.GetMember(reader, result.Member.MemberID, spec.FleetID)
	if err != nil || member == nil {
		t.Fatalf("committed member = %+v, %v", member, err)
	}
	if member.Name != spec.Name || member.Description != spec.Description ||
		member.Placement.WindowOrdinal != spec.Placement.WindowOrdinal ||
		member.Placement.MuxPaneID != nil || member.Placement.MuxWindowID != nil || member.Placement.MuxWindowName != nil {
		t.Fatalf("committed pending member = %+v; want a pending placement and the supplied member details", member)
	}
	run, err := broker.GetRun(reader, result.Run.RunID)
	if err != nil || !reflect.DeepEqual(run, result.Run) {
		t.Fatalf("committed run = %+v, %v; want %+v", run, err, result.Run)
	}
	wantPaths, err := artifact.ForRun(settings.DatabaseIdentity, run.RunID)
	if err != nil || wantPaths != result.Paths || run.RuntimePath != wantPaths.RunDir {
		t.Fatalf("paths = %+v, persisted path = %q; want %+v, error %v", result.Paths, run.RuntimePath, wantPaths, err)
	}
	if run.MemberID != member.MemberID || run.FleetID != spec.FleetID || run.DirectorMemberID != 1 ||
		run.Backend != spec.Placement.CodingAgent || run.LaunchNonce != settings.LaunchNonce ||
		run.OwnerKind != "creator" || run.OwnerEpoch != 1 || run.Status != "starting" || run.CleanupState != "incomplete" ||
		run.OwnerPID != int64(settings.Creator.PID) || run.OwnerStartIdentity != settings.Creator.StartIdentity ||
		!run.DatabaseIdentity.Same(settings.DatabaseIdentity) || run.ResolvedMode != settings.ResolvedMode ||
		!reflect.DeepEqual(run.RequestedMode, settings.RequestedMode) || !reflect.DeepEqual(run.NativeVersion, settings.NativeVersion) {
		t.Fatalf("committed starting-run authority or launch policy differs: %+v", run)
	}
	if _, err := os.Stat(result.Paths.NamespaceDir); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("registration unexpectedly materialized runtime artifacts: %v", err)
	}
}

func pendingFixture(t *testing.T) (*sqlite3.Conn, string, PendingMemberSpec, RunSettings) {
	t.Helper()
	path := filepath.Join(pendingRoot(t), "fleet.db")
	conn, spec, settings := pendingRegistry(t, path)
	return conn, path, spec, settings
}

func pendingRegistry(t *testing.T, path string) (*sqlite3.Conn, PendingMemberSpec, RunSettings) {
	t.Helper()
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := pendingOpen(t, path)
	fleet, err := broker.RegisterFleet(conn, "fleet", func(*sqlite3.Conn, int64) (broker.Placement, error) {
		return broker.Placement{
			Backend: "tmux", MuxSession: "main", CodingAgent: "codex", MuxServer: "/private/fixture",
			MuxWindowID: new("@1"), MuxWindowName: new("director"), MuxPaneID: new("%1"), ColumnSide: "left",
		}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	pendingExec(t, conn, "UPDATE fleets SET last_window_ordinal=4")
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	spec := PendingMemberSpec{
		FleetID: fleet.FleetID, Name: "worker", Description: "test description",
		WindowName: "cafleet-1-5", AdvancesWindowOrdinalFrom: new(int64(4)),
		Placement: broker.Placement{
			Backend: "tmux", MuxSession: "main", CodingAgent: "codex", MuxServer: "/private/fixture",
			WindowOrdinal: 5, ColumnSide: "left",
		},
	}
	settings := RunSettings{
		DatabaseIdentity: identity, Creator: host.ProcessIdentity{PID: 301, StartIdentity: "creator-start"},
		LaunchNonce: strings.Repeat("a", 64), ResolvedMode: "approve-for-me",
		RequestedMode: new("approve-for-me"), NativeVersion: new("0.177.3"),
	}
	return conn, spec, settings
}

func pendingRoot(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "pending-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	return dir
}

func pendingOpen(t *testing.T, path string) *sqlite3.Conn {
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

func pendingExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatalf("%s: %v", sql, err)
	}
}

type pendingSnapshot struct {
	members, placements, runs, ordinal, sequence int64
}

func pendingReadSnapshot(t *testing.T, conn *sqlite3.Conn) pendingSnapshot {
	t.Helper()
	stmt, _, err := conn.Prepare(`SELECT
		(SELECT count(*) FROM members),
		(SELECT count(*) FROM member_placements),
		(SELECT count(*) FROM member_runs),
		(SELECT last_window_ordinal FROM fleets WHERE fleet_id=1),
		COALESCE((SELECT seq FROM sqlite_sequence WHERE name='member_runs'),0)`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() {
		t.Fatalf("pending registration snapshot unavailable: %v", stmt.Err())
	}
	return pendingSnapshot{
		members: stmt.ColumnInt64(0), placements: stmt.ColumnInt64(1), runs: stmt.ColumnInt64(2),
		ordinal: stmt.ColumnInt64(3), sequence: stmt.ColumnInt64(4),
	}
}

func pendingCheckSnapshot(t *testing.T, conn *sqlite3.Conn, want pendingSnapshot) {
	t.Helper()
	if got := pendingReadSnapshot(t, conn); got != want {
		t.Fatalf("registry snapshot = %+v; want %+v", got, want)
	}
}

func pendingCheckRefusal(t *testing.T, conn *sqlite3.Conn, got *PendingRegistration, err error, want string) {
	t.Helper()
	if got != nil || err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("registration = %+v, %v; want no result and error containing %q", got, err, want)
	}
	if !conn.GetAutocommit() {
		t.Fatal("registration left a transaction active after returning")
	}
}
