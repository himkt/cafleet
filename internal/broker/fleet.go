package broker

import (
	"errors"
	"fmt"

	"github.com/ncruces/go-sqlite3"
)

type Fleet struct {
	FleetID, DirectorMemberID int64
	Name, CreatedAt           string
	DeletedAt                 *string
}

type FleetSummary struct {
	FleetID, DirectorMemberID, ActiveMemberCount int64
	Name, CreatedAt                              string
}

func RequireFleet(conn *sqlite3.Conn, fleetID int64) (Fleet, error) {
	stmt, err := prepareFleetQuery(conn, `SELECT fleet_id, name, created_at, deleted_at, director_member_id
		FROM fleets WHERE fleet_id=?1`, fleetID)
	if err != nil {
		return Fleet{}, err
	}
	defer stmt.Close()
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return Fleet{}, databaseError(err)
		}
		return Fleet{}, fmt.Errorf("fleet '%d' not found.", fleetID)
	}
	fleet, err := readFleetFields(stmt)
	if err != nil {
		return Fleet{}, err
	}
	if stmt.ColumnType(3) != sqlite3.NULL {
		deletedAt, err := readText(stmt, 3)
		if err != nil {
			return Fleet{}, err
		}
		fleet.DeletedAt = &deletedAt
	}
	fleet.DirectorMemberID, err = readDirectorID(stmt, 4)
	if err != nil {
		return Fleet{}, err
	}
	return fleet, nil
}

func RequireLiveFleet(conn *sqlite3.Conn, fleetID int64) (Fleet, error) {
	fleet, err := RequireFleet(conn, fleetID)
	if err != nil {
		return Fleet{}, err
	}
	if fleet.DeletedAt != nil {
		return Fleet{}, fmt.Errorf("fleet %d is deleted", fleetID)
	}
	directorID := fleet.DirectorMemberID
	stmt, err := prepareFleetQuery(conn, `SELECT status FROM members WHERE member_id=?1 AND fleet_id=?2`, directorID, fleetID)
	if err != nil {
		return Fleet{}, err
	}
	defer stmt.Close()
	if stmt.Step() {
		active, err := readMemberActive(stmt, 0)
		if err != nil {
			return Fleet{}, err
		}
		if active {
			return fleet, nil
		}
	}
	if err := stmt.Err(); err != nil {
		return Fleet{}, databaseError(err)
	}
	return Fleet{}, fmt.Errorf("fleet %d's root Director (member %d) is not active.", fleetID, directorID)
}

func ListFleets(conn *sqlite3.Conn) ([]FleetSummary, error) {
	stmt, err := prepareFleetQuery(conn, `SELECT f.fleet_id, f.name, f.created_at, f.director_member_id,
			(SELECT COUNT(*) FROM members m WHERE m.fleet_id=f.fleet_id AND m.status='active')
		FROM fleets f WHERE f.deleted_at IS NULL ORDER BY f.created_at DESC, f.fleet_id DESC`)
	if err != nil {
		return nil, err
	}
	defer stmt.Close()
	fleets := []FleetSummary{}
	for stmt.Step() {
		fleet, err := readFleetFields(stmt)
		if err != nil {
			return nil, err
		}
		directorID, err := readDirectorID(stmt, 3)
		if err != nil {
			return nil, err
		}
		count, err := readInt64(stmt, 4)
		if err != nil {
			return nil, err
		}
		fleets = append(fleets, FleetSummary{
			FleetID: fleet.FleetID, DirectorMemberID: directorID, ActiveMemberCount: count,
			Name: fleet.Name, CreatedAt: fleet.CreatedAt,
		})
	}
	if err := stmt.Err(); err != nil {
		return nil, databaseError(err)
	}
	return fleets, nil
}

func readFleetFields(stmt *sqlite3.Stmt) (Fleet, error) {
	id, err := readInt64(stmt, 0)
	if err != nil {
		return Fleet{}, err
	}
	name, err := readText(stmt, 1)
	if err != nil {
		return Fleet{}, err
	}
	createdAt, err := readText(stmt, 2)
	if err != nil {
		return Fleet{}, err
	}
	return Fleet{FleetID: id, Name: name, CreatedAt: createdAt}, nil
}

func readDirectorID(stmt *sqlite3.Stmt, column int) (int64, error) {
	if stmt.ColumnType(column) != sqlite3.INTEGER {
		return 0, errors.New("invalid stored value for fleets.director_member_id: unexpected SQLite value")
	}
	return stmt.ColumnInt64(column), nil
}

func readMemberActive(stmt *sqlite3.Stmt, column int) (bool, error) {
	status, err := readText(stmt, column)
	if err != nil {
		return false, err
	}
	switch status {
	case "active":
		return true, nil
	case "deregistered":
		return false, nil
	default:
		return false, fmt.Errorf("invalid stored value for members.status: %s", status)
	}
}

func prepareFleetQuery(conn *sqlite3.Conn, query string, parameters ...int64) (*sqlite3.Stmt, error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return nil, databaseError(err)
	}
	for index, parameter := range parameters {
		if err := stmt.BindInt64(index+1, parameter); err != nil {
			stmt.Close()
			return nil, databaseError(err)
		}
	}
	return stmt, nil
}
