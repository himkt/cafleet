package broker

import (
	"errors"
	"fmt"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestRegisterFleetCommitsBindingAndDirectorAsOneUnit(t *testing.T) {
	conn, peer := registrationFixture(t)
	placement := registrationDirectorPlacement()
	var callbackIDs []int64
	created, err := RegisterFleet(conn, "new fleet", func(tx *sqlite3.Conn, fleetID int64) (Placement, error) {
		callbackIDs = append(callbackIDs, fleetID)
		if tx != conn || tx.GetAutocommit() || fleetID <= 0 {
			t.Fatal("Director binding requires the owning transaction and an allocated fleet ID")
		}
		if got := messageTestCount(t, tx, "SELECT count(*) FROM fleets WHERE director_member_id IS NULL"); got != 1 {
			t.Fatalf("unbound fleet rows inside callback = %d; want 1", got)
		}
		if err := bindRegistrationFixture(tx, fleetID); err != nil {
			return Placement{}, err
		}
		assertRegistrationEmpty(t, peer)
		return placement, nil
	})
	if err != nil || !conn.GetAutocommit() || created.FleetID <= 0 || !reflect.DeepEqual(callbackIDs, []int64{created.FleetID}) {
		t.Fatalf("registration = %+v, %v; callback IDs %v; autocommit %t", created, err, callbackIDs, conn.GetAutocommit())
	}
	director := created.Director
	if created.Name != "new fleet" || director.Kind != "director" || director.FleetID != created.FleetID ||
		director.Name != "Director" || director.Description != "Root Director for this fleet" ||
		director.RegisteredAt != created.CreatedAt || director.Runtime != nil {
		t.Fatalf("created fleet or Director differs from recorded registration: %+v", created)
	}
	if _, err := time.Parse("2006-01-02T15:04:05.000000+00:00", created.CreatedAt); err != nil {
		t.Fatalf("noncanonical registration timestamp %q: %v", created.CreatedAt, err)
	}
	fleet, err := RequireLiveFleet(peer, created.FleetID)
	if err != nil || fleet.DirectorMemberID != director.MemberID {
		t.Fatalf("visible root = %+v, %v; want Director %d", fleet, err, director.MemberID)
	}
	if got := messageTestCount(t, peer, fmt.Sprintf("SELECT count(*) FROM director_sessions WHERE fleet_id=%d", fleet.FleetID)); got != 1 {
		t.Fatalf("committed bindings for fleet %d = %d; want 1", fleet.FleetID, got)
	}
	placement.CreatedAt = created.CreatedAt
	got, err := DirectorPlacement(peer, fleet.FleetID)
	if err != nil || !reflect.DeepEqual(got, placement) || !reflect.DeepEqual(director.Placement, placement) {
		t.Fatalf("root placement = %+v, %v; returned Director placement %+v; want %+v", got, err, director.Placement, placement)
	}
}

func TestRegisterFleetRollsBackBindingAndFleetAfterFailure(t *testing.T) {
	bindingFailure := errors.New("injected binding rejection")
	for _, tc := range []struct {
		name, trigger, want string
		bindingFailure      error
		rejectCommit        bool
	}{
		{name: "binding fails", bindingFailure: bindingFailure, want: bindingFailure.Error()},
		{name: "placement insert fails", trigger: `CREATE TEMP TRIGGER deny_root BEFORE INSERT ON member_placements
			BEGIN SELECT RAISE(ABORT, 'injected placement rejection'); END`, want: "injected placement rejection"},
		{name: "placement readback fails", trigger: `CREATE TEMP TRIGGER corrupt_root AFTER INSERT ON member_placements
			BEGIN UPDATE member_placements SET backend=X'00' WHERE member_id=NEW.member_id; END`,
			want: "invalid stored value for member_placements.backend: unexpected SQLite value"},
		{name: "commit fails and SQLite ends transaction", rejectCommit: true,
			want: "fleet registration outcome is unconfirmed: SQLite ended the transaction after a failed commit"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, peer := registrationFixture(t)
			if tc.trigger != "" {
				eventExec(t, conn, tc.trigger)
			}
			if tc.rejectCommit {
				conn.CommitHook(func() bool { return false })
			}
			_, err := RegisterFleet(conn, "abandoned", func(tx *sqlite3.Conn, fleetID int64) (Placement, error) {
				if err := bindRegistrationFixture(tx, fleetID); err != nil {
					return Placement{}, err
				}
				return registrationDirectorPlacement(), tc.bindingFailure
			})
			if err == nil || !strings.Contains(err.Error(), tc.want) || !conn.GetAutocommit() {
				t.Fatalf("registration error = %v, autocommit = %t; want %q and a completed rollback", err, conn.GetAutocommit(), tc.want)
			}
			if tc.bindingFailure != nil && !errors.Is(err, tc.bindingFailure) {
				t.Fatalf("registration lost the callback error: %v", err)
			}
			assertRegistrationEmpty(t, conn)
			assertRegistrationEmpty(t, peer)
		})
	}
}

func TestDirectorPlacementRemainsReadableAfterFleetDeletion(t *testing.T) {
	conn, _ := registrationFixture(t)
	created := registerFixtureFleet(t, conn)
	before, err := DirectorPlacement(conn, created.FleetID)
	if err != nil {
		t.Fatal(err)
	}
	eventExec(t, conn, "UPDATE fleets SET deleted_at=created_at; UPDATE members SET status='deregistered'")
	got, err := DirectorPlacement(conn, created.FleetID)
	if err != nil || !reflect.DeepEqual(got, before) {
		t.Fatalf("historical placement = %+v, %v; want %+v", got, err, before)
	}
	eventExec(t, conn, "DELETE FROM member_placements")
	for _, fleetID := range []int64{created.FleetID, created.FleetID + 1} {
		_, err := DirectorPlacement(conn, fleetID)
		fleetCheckError(t, err, fmt.Sprintf("fleet %d has no recorded Director placement; re-create the fleet with 'cafleet fleet create'.", fleetID))
	}
	eventExec(t, conn, "UPDATE fleets SET director_member_id=NULL")
	_, err = DirectorPlacement(conn, created.FleetID)
	fleetCheckError(t, err, "invalid stored value for fleets.director_member_id: unexpected SQLite value")
}

func TestRegisterPendingMemberAndDeregisterWithoutRemovingHistory(t *testing.T) {
	conn, peer := registrationFixture(t)
	created := registerFixtureFleet(t, conn)
	pending := registrationDirectorPlacement()
	pending.MuxWindowID, pending.MuxWindowName, pending.MuxPaneID = nil, nil, nil
	pending.WindowOrdinal, pending.ColumnSide = 3, "right"
	registration := conn.Begin()
	defer rollbackRegistration(t, conn, registration)
	member, directorID, err := RegisterMemberRows(conn, created.FleetID, "worker", "pending assignment", pending)
	if err != nil || conn.GetAutocommit() || directorID != created.Director.MemberID || member.Name != "worker" || member.MemberID <= 0 {
		t.Fatalf("registered member = %+v, Director %d, %v; want an uncommitted ordinary member", member, directorID, err)
	}
	if got, err := GetMember(peer, member.MemberID, created.FleetID); err != nil || got != nil {
		t.Fatalf("independent member read before commit = %+v, %v; want nil", got, err)
	}
	if err := registration.Commit(); err != nil {
		t.Fatal(err)
	}
	pending.CreatedAt = member.RegisteredAt
	got, err := GetMember(peer, member.MemberID, created.FleetID)
	if err != nil || got == nil || got.Kind != "member" || got.Description != "pending assignment" ||
		got.RegisteredAt != member.RegisteredAt || !reflect.DeepEqual(got.Placement, pending) {
		t.Fatalf("committed member = %+v, %v; want pending ordinary member", got, err)
	}
	message, err := SendMessage(conn, directorID, member.MemberID, "keep this history")
	if err != nil {
		t.Fatal(err)
	}
	deregistration := conn.Begin()
	defer rollbackRegistration(t, conn, deregistration)
	if changed, err := DeregisterMemberRows(conn, directorID); changed || err == nil {
		t.Fatalf("live Director deregistration = %t, %v; want rejection", changed, err)
	} else {
		fleetCheckError(t, err, "cannot deregister the root Director; use 'cafleet fleet delete' instead")
	}
	if changed, err := DeregisterMemberRows(conn, member.MemberID); !changed || err != nil || conn.GetAutocommit() {
		t.Fatalf("ordinary deregistration = %t, %v, autocommit %t; want an open caller transaction", changed, err, conn.GetAutocommit())
	}
	if err := deregistration.Commit(); err != nil {
		t.Fatal(err)
	}
	if got, err := GetMember(peer, member.MemberID, created.FleetID); err != nil || got != nil {
		t.Fatalf("deregistered member read = %+v, %v; want nil", got, err)
	}
	if _, err := ActiveMember(peer, directorID); err != nil {
		t.Fatalf("rejected root deregistration changed the Director: %v", err)
	}
	if got, err := GetMessage(peer, message.MessageID); err != nil || got != message {
		t.Fatalf("historical message = %+v, %v; want %+v", got, err, message)
	}
	if n := messageTestCount(t, peer, fmt.Sprintf("SELECT count(*) FROM members WHERE member_id=%d AND status='deregistered'", member.MemberID)); n != 1 {
		t.Fatalf("deregistered member rows = %d; want 1", n)
	}
	if n := messageTestCount(t, peer, fmt.Sprintf("SELECT count(*) FROM member_placements WHERE member_id=%d", member.MemberID)); n != 0 {
		t.Fatalf("deregistered placement rows = %d; want 0", n)
	}
	if changed, err := DeregisterMemberRows(conn, member.MemberID); changed || err != nil {
		t.Fatalf("repeated deregistration = %t, %v; want false, nil", changed, err)
	}
}

func TestRegisterMemberRowsLetsCallerRollBackAfterPlacementFailure(t *testing.T) {
	conn, peer := registrationFixture(t)
	created := registerFixtureFleet(t, conn)
	eventExec(t, conn, `CREATE TEMP TRIGGER deny_worker BEFORE INSERT ON member_placements
		BEGIN SELECT RAISE(ABORT, 'injected ordinary placement rejection'); END`)
	tx := conn.Begin()
	defer rollbackRegistration(t, conn, tx)
	_, _, err := RegisterMemberRows(conn, created.FleetID, "unplaced", "", registrationDirectorPlacement())
	if err == nil || !strings.Contains(err.Error(), "injected ordinary placement rejection") || conn.GetAutocommit() {
		t.Fatalf("registration error = %v, autocommit %t; want placement failure inside caller transaction", err, conn.GetAutocommit())
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	if n := messageTestCount(t, peer, "SELECT count(*) FROM members"); n != 1 {
		t.Fatalf("members after caller rollback = %d; want only the Director", n)
	}
	eventExec(t, conn, "UPDATE fleets SET deleted_at=created_at; DROP TRIGGER deny_worker")
	_, _, err = RegisterMemberRows(conn, created.FleetID, "blocked", "", registrationDirectorPlacement())
	fleetCheckError(t, err, fmt.Sprintf("fleet %d is deleted", created.FleetID))
}

func registrationFixture(t *testing.T) (*sqlite3.Conn, *sqlite3.Conn) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "registration.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := eventOpen(t, path)
	eventExec(t, conn, `INSERT INTO director_sessions(session_id,runner_pid,runner_started_at,executable_identity,
		native_pid,native_started_at,database_identity,coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id)
		VALUES('registration-fixture',1,'runner-generation','fixture-executable',2,'native-generation','{}',
		'codex','tmux','/fixture/tmux.sock','new fleet','@1','%1')`)
	return conn, eventOpen(t, path)
}

func rollbackRegistration(t *testing.T, conn *sqlite3.Conn, tx sqlite3.Txn) {
	t.Helper()
	if !conn.GetAutocommit() {
		if err := tx.Rollback(); err != nil {
			t.Errorf("roll back test transaction: %v", err)
		}
	}
}

func bindRegistrationFixture(conn *sqlite3.Conn, fleetID int64) error {
	err := conn.Exec(fmt.Sprintf("UPDATE director_sessions SET fleet_id=%d WHERE session_id='registration-fixture' AND fleet_id IS NULL", fleetID))
	if err == nil && conn.Changes() != 1 {
		return errors.New("fixture Director binding did not change one row")
	}
	return err
}

func assertRegistrationEmpty(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	if n := messageTestCount(t, conn, `SELECT (SELECT count(*) FROM fleets) + (SELECT count(*) FROM members)
		+ (SELECT count(*) FROM member_placements) + (SELECT count(*) FROM director_sessions WHERE fleet_id IS NOT NULL)`); n != 0 {
		t.Fatalf("abandoned registration left %d fleet, member, placement, or bound session rows", n)
	}
}

func registrationDirectorPlacement() Placement {
	windowID, windowName, paneID := "@1", "main", "%1"
	return Placement{Backend: "tmux", MuxSession: "new fleet", MuxWindowID: &windowID, MuxWindowName: &windowName,
		MuxPaneID: &paneID, ColumnSide: "left", CodingAgent: "codex", MuxServer: "/fixture/tmux.sock"}
}

func registerFixtureFleet(t *testing.T, conn *sqlite3.Conn) CreatedFleet {
	t.Helper()
	created, err := RegisterFleet(conn, "fixture fleet", func(tx *sqlite3.Conn, id int64) (Placement, error) {
		return registrationDirectorPlacement(), bindRegistrationFixture(tx, id)
	})
	if err != nil {
		t.Fatal(err)
	}
	return created
}
