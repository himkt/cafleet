package broker

import (
	"path/filepath"
	"reflect"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestRequireFleetReadsArchivedRecord(t *testing.T) {
	conn := fleetRegistry(t)
	fleetExec(t, conn, "UPDATE fleets SET deleted_at='2026-01-03T00:00:00Z' WHERE fleet_id=1")
	deleted := "2026-01-03T00:00:00Z"
	want := Fleet{
		FleetID: 1, DirectorMemberID: 11, Name: "newer",
		CreatedAt: "2026-01-02T00:00:00Z", DeletedAt: &deleted,
	}
	got, err := RequireFleet(conn, 1)
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("RequireFleet(1) = %+v, %v; want %+v", got, err, want)
	}
}

func TestFleetReadsRejectMissingID(t *testing.T) {
	conn := fleetRegistry(t)
	const want = "fleet '99' not found."
	_, err := RequireFleet(conn, 99)
	fleetCheckError(t, err, want)
	_, err = RequireLiveFleet(conn, 99)
	fleetCheckError(t, err, want)
}

func TestRequireLiveFleetChecksRootDirector(t *testing.T) {
	t.Run("active", func(t *testing.T) {
		conn := fleetRegistry(t)
		want := Fleet{FleetID: 1, DirectorMemberID: 11, Name: "newer", CreatedAt: "2026-01-02T00:00:00Z"}
		got, err := RequireLiveFleet(conn, 1)
		if err != nil || !reflect.DeepEqual(got, want) {
			t.Fatalf("RequireLiveFleet(1) = %+v, %v; want %+v", got, err, want)
		}
	})

	for _, tc := range []struct {
		name, change, want string
	}{
		{"deleted before director status", "UPDATE members SET status='bad' WHERE member_id=11; UPDATE fleets SET deleted_at='2026-01-03T00:00:00Z' WHERE fleet_id=1", "fleet 1 is deleted"},
		{"deregistered director", "UPDATE members SET status='deregistered' WHERE member_id=11", "fleet 1's root Director (member 11) is not active."},
		{"director belongs to another fleet", "UPDATE fleets SET director_member_id=21 WHERE fleet_id=1", "fleet 1's root Director (member 21) is not active."},
		{"unrecognized status", "UPDATE members SET status='pending' WHERE member_id=11", "invalid stored value for members.status: pending"},
		{"nontext status", "UPDATE members SET status=x'616374697665' WHERE member_id=11", "database error: Invalid column type Blob at index: 0, name: status"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn := fleetRegistry(t)
			fleetExec(t, conn, tc.change)
			_, err := RequireLiveFleet(conn, 1)
			fleetCheckError(t, err, tc.want)
		})
	}
}

func TestListFleetsOrdersVisibleRowsAndCountsActiveMembers(t *testing.T) {
	conn := fleetRegistry(t)
	got, err := ListFleets(conn)
	want := []FleetSummary{
		{FleetID: 1, DirectorMemberID: 11, ActiveMemberCount: 2, Name: "newer", CreatedAt: "2026-01-02T00:00:00Z"},
		{FleetID: 3, DirectorMemberID: 31, ActiveMemberCount: 0, Name: "idle", CreatedAt: "2026-01-01T00:00:00Z"},
		{FleetID: 2, DirectorMemberID: 21, ActiveMemberCount: 1, Name: "older", CreatedAt: "2026-01-01T00:00:00Z"},
	}
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("ListFleets() = %+v, %v; want %+v", got, err, want)
	}
}

func TestFleetReadsRejectInvalidStoredValues(t *testing.T) {
	for _, tc := range []struct {
		name, change, want string
		inList, bypassFK   bool
	}{
		{"null director", "director_member_id=NULL", "invalid stored value for fleets.director_member_id: unexpected SQLite value", true, false},
		{"noninteger director", "director_member_id=21.5", "invalid stored value for fleets.director_member_id: unexpected SQLite value", true, true},
		{"blob name", "name=x'6f6c646572'", "database error: Invalid column type Blob at index: 1, name: name", true, false},
		{"invalid UTF-8 name", "name=CAST(x'ff' AS TEXT)", "database error: invalid utf-8 sequence of 1 bytes from index 0 at index 1", true, false},
		{"blob creation timestamp", "created_at=x'32303236'", "database error: Invalid column type Blob at index: 2, name: created_at", true, false},
		{"blob deletion timestamp", "deleted_at=x'32303236'", "database error: Invalid column type Blob at index: 3, name: deleted_at", false, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn := fleetRegistry(t)
			if tc.bypassFK {
				fleetExec(t, conn, "PRAGMA foreign_keys=OFF")
			}
			fleetExec(t, conn, "UPDATE fleets SET "+tc.change+" WHERE fleet_id=2")
			if tc.bypassFK {
				fleetExec(t, conn, "PRAGMA foreign_keys=ON")
			}
			_, err := RequireFleet(conn, 2)
			fleetCheckError(t, err, tc.want)
			_, err = RequireLiveFleet(conn, 2)
			fleetCheckError(t, err, tc.want)
			if tc.inList {
				rows, err := ListFleets(conn)
				fleetCheckError(t, err, tc.want)
				if len(rows) != 0 {
					t.Fatalf("ListFleets returned partial rows: %+v", rows)
				}
			}
		})
	}
}

func fleetRegistry(t *testing.T) *sqlite3.Conn {
	t.Helper()
	registryPath := filepath.Join(t.TempDir(), "fleets.db")
	if _, err := storage.Prepare(registryPath); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(registryPath, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	fleetExec(t, conn, `
		INSERT INTO fleets(fleet_id, name, created_at, deleted_at) VALUES
			(1, 'newer', '2026-01-02T00:00:00Z', NULL),
			(2, 'older', '2026-01-01T00:00:00Z', NULL),
			(3, 'idle', '2026-01-01T00:00:00Z', NULL),
			(4, 'archived', '2026-01-03T00:00:00Z', '2026-01-04T00:00:00Z');
		INSERT INTO members(member_id, fleet_id, name, status, registered_at) VALUES
			(11, 1, 'Director', 'active', '2026-01-02T00:00:00Z'),
			(12, 1, 'Worker', 'active', '2026-01-02T00:00:00Z'),
			(13, 1, 'Former worker', 'deregistered', '2026-01-02T00:00:00Z'),
			(21, 2, 'Director', 'active', '2026-01-01T00:00:00Z'),
			(31, 3, 'Director', 'deregistered', '2026-01-01T00:00:00Z'),
			(41, 4, 'Director', 'deregistered', '2026-01-03T00:00:00Z');
		UPDATE fleets SET director_member_id=fleet_id*10+1;
	`)
	return conn
}

func fleetExec(t *testing.T, conn *sqlite3.Conn, query string) {
	t.Helper()
	if err := conn.Exec(query); err != nil {
		t.Fatalf("%s: %v", query, err)
	}
}

func fleetCheckError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v; want %q", err, want)
	}
}
