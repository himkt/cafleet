package broker

import (
	"errors"
	"fmt"
	"time"

	"github.com/ncruces/go-sqlite3"
)

type CreatedFleet struct {
	FleetID         int64
	Name, CreatedAt string
	Director        MemberRecord
}

type RegisteredMember struct {
	MemberID           int64
	Name, RegisteredAt string
}

func RegisterFleet(conn *sqlite3.Conn, name string,
	director func(conn *sqlite3.Conn, fleetID int64) (Placement, error)) (_ CreatedFleet, err error) {
	if director == nil {
		return CreatedFleet{}, errors.New("fleet registration requires a Director binding")
	}
	now := registrationTimestamp()
	tx, err := conn.BeginImmediate()
	if err != nil {
		return CreatedFleet{}, databaseError(err)
	}
	defer func() {
		if !conn.GetAutocommit() {
			if cleanup := tx.Rollback(); cleanup != nil {
				err = errors.Join(err, fmt.Errorf("rolling back fleet registration failed: %w", cleanup))
			}
		}
	}()

	fleetID, err := insertRegistrationID(conn, `INSERT INTO fleets (name, created_at) VALUES (?1, ?2) RETURNING fleet_id`,
		func(stmt *sqlite3.Stmt) error { return errors.Join(stmt.BindText(1, name), stmt.BindText(2, now)) })
	if err != nil {
		return CreatedFleet{}, err
	}
	placement, err := director(conn, fleetID)
	if err != nil {
		return CreatedFleet{}, err
	}
	if conn.GetAutocommit() {
		return CreatedFleet{}, errors.New("Director binding ended the fleet registration transaction")
	}
	if placement.MuxWindowID == nil || placement.MuxWindowName == nil || placement.MuxPaneID == nil || placement.WindowOrdinal != 0 {
		return CreatedFleet{}, errors.New("the Director placement records its pane in the Director window")
	}
	directorID, err := insertRegisteredMember(conn, fleetID, "Director", "Root Director for this fleet", now, placement)
	if err != nil {
		return CreatedFleet{}, err
	}
	err = execStatement(conn, `UPDATE fleets SET director_member_id=?1 WHERE fleet_id=?2`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, directorID), stmt.BindInt64(2, fleetID))
	})
	if err != nil {
		return CreatedFleet{}, err
	}
	if conn.Changes() != 1 {
		return CreatedFleet{}, errors.New("fleet registration did not link the root Director")
	}
	record, err := GetMember(conn, directorID, fleetID)
	if err != nil {
		return CreatedFleet{}, err
	}
	if record == nil {
		return CreatedFleet{}, errors.New("the created root Director is active and has a recorded placement")
	}
	if err := tx.Commit(); err != nil {
		failure := databaseError(err)
		if conn.GetAutocommit() {
			failure = errors.Join(failure, errors.New("fleet registration outcome is unconfirmed: SQLite ended the transaction after a failed commit"))
		}
		return CreatedFleet{}, failure
	}
	return CreatedFleet{FleetID: fleetID, Name: name, CreatedAt: now, Director: *record}, nil
}

func DirectorPlacement(conn *sqlite3.Conn, fleetID int64) (_ Placement, err error) {
	const query = `SELECT f.director_member_id, p.member_id, ` + PlacementColumns + ` FROM fleets f
		LEFT JOIN members m ON m.member_id=f.director_member_id
		LEFT JOIN member_placements p ON p.member_id=f.director_member_id
		WHERE f.fleet_id=?1`
	stmt, err := prepareFleetQuery(conn, query, fleetID)
	if err != nil {
		return Placement{}, err
	}
	defer closeMessageStatement(stmt, &err)
	missing := func() error {
		return fmt.Errorf("fleet %d has no recorded Director placement; re-create the fleet with 'cafleet fleet create'.", fleetID)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return Placement{}, databaseError(err)
		}
		return Placement{}, missing()
	}
	if _, err := readDirectorID(stmt, 0); err != nil {
		return Placement{}, err
	}
	if stmt.ColumnType(1) == sqlite3.NULL {
		return Placement{}, missing()
	}
	if _, err := readInt64(stmt, 1); err != nil {
		return Placement{}, err
	}
	return ReadPlacement(stmt, 2)
}

func RegisterMemberRows(conn *sqlite3.Conn, fleetID int64, name, description string, placement Placement) (RegisteredMember, int64, error) {
	fleet, err := RequireLiveFleet(conn, fleetID)
	if err != nil {
		return RegisteredMember{}, 0, err
	}
	now := registrationTimestamp()
	id, err := insertRegisteredMember(conn, fleetID, name, description, now, placement)
	if err != nil {
		return RegisteredMember{}, 0, err
	}
	return RegisteredMember{MemberID: id, Name: name, RegisteredAt: now}, fleet.DirectorMemberID, nil
}

func DeregisterMemberRows(conn *sqlite3.Conn, memberID int64) (bool, error) {
	root, err := readRunIDs(conn, `SELECT EXISTS(SELECT 1 FROM fleets WHERE director_member_id=?1 AND deleted_at IS NULL)`, memberID)
	if err != nil {
		return false, err
	}
	if len(root) != 1 {
		return false, errors.New("Director membership query must return one row")
	}
	if root[0] != 0 {
		return false, errors.New("cannot deregister the root Director; use 'cafleet fleet delete' instead")
	}
	bindMember := func(stmt *sqlite3.Stmt) error { return stmt.BindInt64(1, memberID) }
	if err := execStatement(conn, `UPDATE members SET status='deregistered' WHERE member_id=?1 AND status='active'`, bindMember); err != nil {
		return false, err
	}
	if conn.Changes() == 0 {
		return false, nil
	}
	if err := execStatement(conn, `DELETE FROM member_placements WHERE member_id=?1`, bindMember); err != nil {
		return false, err
	}
	return true, nil
}

func insertRegisteredMember(conn *sqlite3.Conn, fleetID int64, name, description, at string, placement Placement) (int64, error) {
	memberID, err := insertRegistrationID(conn, `INSERT INTO members (fleet_id, name, status, registered_at, description)
		VALUES (?1, ?2, 'active', ?3, ?4) RETURNING member_id`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, fleetID), stmt.BindText(2, name), stmt.BindText(3, at), stmt.BindText(4, description))
	})
	if err != nil {
		return 0, err
	}
	err = execStatement(conn, `INSERT INTO member_placements
		(member_id, mux_session, mux_window_id, mux_window_name, window_ordinal,
		 mux_pane_id, backend, mux_server, coding_agent, column_side)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, memberID), stmt.BindText(2, placement.MuxSession),
			bindRegistrationText(stmt, 3, placement.MuxWindowID), bindRegistrationText(stmt, 4, placement.MuxWindowName),
			stmt.BindInt64(5, placement.WindowOrdinal), bindRegistrationText(stmt, 6, placement.MuxPaneID),
			stmt.BindText(7, placement.Backend), stmt.BindText(8, placement.MuxServer),
			stmt.BindText(9, placement.CodingAgent), stmt.BindText(10, string(placement.ColumnSide)))
	})
	if err != nil {
		return 0, err
	}
	if conn.Changes() != 1 {
		return 0, errors.New("member registration did not insert a placement")
	}
	return memberID, nil
}

func insertRegistrationID(conn *sqlite3.Conn, query string, bind func(*sqlite3.Stmt) error) (_ int64, err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return 0, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := bind(stmt); err != nil {
		return 0, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return 0, databaseError(err)
		}
		return 0, errors.New("database error: Query returned no rows")
	}
	id, err := readInt64(stmt, 0)
	if err != nil {
		return 0, err
	}
	if stmt.Step() {
		return 0, errors.New("registration inserted more than one row")
	}
	if err := stmt.Err(); err != nil {
		return 0, databaseError(err)
	}
	return id, nil
}

func bindRegistrationText(stmt *sqlite3.Stmt, index int, value *string) error {
	if value == nil {
		return stmt.BindNull(index)
	}
	return stmt.BindText(index, *value)
}

func registrationTimestamp() string {
	return time.Now().UTC().Format("2006-01-02T15:04:05.000000+00:00")
}
