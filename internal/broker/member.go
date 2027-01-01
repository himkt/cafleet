package broker

import (
	"fmt"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/clock"
	"github.com/ncruces/go-sqlite3"
)

type MemberKind string
type ColumnSide string

type Placement struct {
	Backend, MuxSession, CodingAgent, CreatedAt, MuxServer string
	MuxWindowID, MuxWindowName, MuxPaneID                  *string
	WindowOrdinal                                          int64
	ColumnSide                                             ColumnSide
}

type MemberRecord struct {
	MemberID, FleetID               int64
	Name, RegisteredAt, Description string
	Kind                            MemberKind
	Placement                       Placement
	Runtime                         *RuntimeSnapshot
}

type MemberActivity struct {
	Member             MemberRecord
	LastSent, LastRecv *string
	Idle               *int64
}

const PlacementColumns = "p.backend, p.mux_session, p.mux_window_id, p.mux_window_name, p.window_ordinal, p.mux_pane_id, p.coding_agent, m.registered_at, p.mux_server, p.column_side"

const memberColumns = `m.member_id, m.fleet_id, m.name, f.director_member_id=m.member_id, m.description, ` + PlacementColumns

const memberFrom = ` FROM members m JOIN fleets f ON f.fleet_id=m.fleet_id JOIN member_placements p ON p.member_id=m.member_id`

func GetMember(conn *sqlite3.Conn, memberID, fleetID int64) (*MemberRecord, error) {
	if _, err := RequireLiveFleet(conn, fleetID); err != nil {
		return nil, err
	}
	rows, err := queryMemberRows(conn, `SELECT `+memberColumns+memberFrom+
		` WHERE m.member_id=?1 AND m.fleet_id=?2 AND m.status='active'`, readMemberRecord, memberID, fleetID)
	if err != nil || len(rows) == 0 {
		return nil, err
	}
	member := rows[0]
	member.Runtime, err = MemberRuntime(conn, memberID)
	if err != nil {
		return nil, err
	}
	return &member, nil
}

func ActiveMember(conn *sqlite3.Conn, memberID int64) (MemberRecord, error) {
	fleetID, active, err := messageMemberFleet(conn, memberID)
	if err != nil {
		return MemberRecord{}, err
	}
	if !active {
		return MemberRecord{}, fmt.Errorf("Member %d not found", memberID)
	}
	member, err := GetMember(conn, memberID, fleetID)
	if err != nil {
		return MemberRecord{}, err
	}
	if member == nil {
		return MemberRecord{}, fmt.Errorf("Member %d not found", memberID)
	}
	return *member, nil
}

func ListMembers(conn *sqlite3.Conn, fleetID int64) ([]MemberRecord, error) {
	if _, err := RequireLiveFleet(conn, fleetID); err != nil {
		return nil, err
	}
	return queryMemberRows(conn, `SELECT `+memberColumns+memberFrom+
		` WHERE m.fleet_id=?1 AND m.status='active' ORDER BY m.member_id`, readMemberRecord, fleetID)
}

func MemberActivities(conn *sqlite3.Conn, fleetID int64, now time.Time) ([]MemberActivity, error) {
	if _, err := RequireLiveFleet(conn, fleetID); err != nil {
		return nil, err
	}
	const query = `SELECT ` + memberColumns + `,
		(SELECT MAX(created_at) FROM messages WHERE from_member_id=m.member_id) AS last_sent,
		(SELECT MAX(created_at) FROM messages WHERE to_member_id=m.member_id) AS last_recv` + memberFrom +
		` WHERE m.fleet_id=?1 AND m.status='active' ORDER BY m.member_id`
	return queryMemberRows(conn, query, func(stmt *sqlite3.Stmt) (MemberActivity, error) {
		member, err := readMemberRecord(stmt)
		if err != nil {
			return MemberActivity{}, err
		}
		columns := eventColumns{stmt: stmt, index: placementOffset + placementColumnCount}
		sent, received := columns.optionalText(), columns.optionalText()
		if columns.err != nil {
			return MemberActivity{}, columns.err
		}
		idle, err := memberIdle(now, sent, received)
		if err != nil {
			return MemberActivity{}, err
		}
		return MemberActivity{Member: member, LastSent: sent, LastRecv: received, Idle: idle}, nil
	}, fleetID)
}

func memberIdle(now time.Time, sent, received *string) (*int64, error) {
	var latest *time.Time
	for _, stamp := range []*string{sent, received} {
		if stamp == nil {
			continue
		}
		parsed, err := clock.ParseRFC3339(*stamp)
		if err != nil {
			return nil, eventInvalid("messages.created_at", *stamp)
		}
		if latest == nil || parsed.After(*latest) {
			latest = &parsed
		}
	}
	if latest == nil {
		return nil, nil
	}
	var seconds int64
	if now.After(*latest) {
		seconds = now.Unix() - latest.Unix()
		if now.Nanosecond() < latest.Nanosecond() {
			seconds--
		}
	}
	return &seconds, nil
}

func queryMemberRows[T any](conn *sqlite3.Conn, query string, read func(*sqlite3.Stmt) (T, error), args ...int64) (_ []T, err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	for i, value := range args {
		if err := stmt.BindInt64(i+1, value); err != nil {
			return nil, databaseError(err)
		}
	}
	rows := []T{}
	for stmt.Step() {
		row, err := read(stmt)
		if err != nil {
			return nil, err
		}
		rows = append(rows, row)
	}
	if err := stmt.Err(); err != nil {
		return nil, databaseError(err)
	}
	return rows, nil
}

const placementOffset = 5
const placementColumnCount = 10

func readMemberRecord(stmt *sqlite3.Stmt) (MemberRecord, error) {
	placement, err := ReadPlacement(stmt, placementOffset)
	if err != nil {
		return MemberRecord{}, err
	}
	columns := eventColumns{stmt: stmt}
	id, fleet, name := columns.integer(), columns.integer(), columns.text()
	if columns.err != nil {
		return MemberRecord{}, columns.err
	}
	description, err := placementText(stmt, 4, "members.description")
	if err != nil {
		return MemberRecord{}, err
	}
	director, err := columns.integer(), columns.err
	if err != nil {
		return MemberRecord{}, err
	}
	kind := MemberKind("member")
	if director != 0 {
		kind = "director"
	}
	return MemberRecord{
		MemberID: id, FleetID: fleet, Name: name, RegisteredAt: placement.CreatedAt, Description: description,
		Kind: kind, Placement: placement,
	}, nil
}

func ReadPlacement(stmt *sqlite3.Stmt, offset int) (Placement, error) {
	backend, err := placementText(stmt, offset, "member_placements.backend")
	if err != nil {
		return Placement{}, err
	}
	switch backend {
	case "tmux", "herdr":
	default:
		return Placement{}, eventInvalid("member_placements.backend", backend)
	}
	session, err := placementText(stmt, offset+1, "member_placements.mux_session")
	if err != nil {
		return Placement{}, err
	}
	windowID, err := optionalPlacementText(stmt, offset+2, "member_placements.mux_window_id")
	if err != nil {
		return Placement{}, err
	}
	windowName, err := optionalPlacementText(stmt, offset+3, "member_placements.mux_window_name")
	if err != nil {
		return Placement{}, err
	}
	ordinal, err := readInt64(stmt, offset+4)
	if err != nil {
		return Placement{}, err
	}
	side, err := readRunEnum[ColumnSide](stmt, offset+9, "member_placements.column_side", "left", "right")
	if err != nil {
		return Placement{}, err
	}
	pane, err := optionalPlacementText(stmt, offset+5, "member_placements.mux_pane_id")
	if err != nil {
		return Placement{}, err
	}
	agent, err := placementText(stmt, offset+6, "member_placements.coding_agent")
	if err != nil {
		return Placement{}, err
	}
	switch agent {
	case "claude", "codex", "opencode":
	default:
		return Placement{}, eventInvalid("member_placements.coding_agent", agent)
	}
	created, err := placementText(stmt, offset+7, "members.registered_at")
	if err != nil {
		return Placement{}, err
	}
	server, err := placementText(stmt, offset+8, "member_placements.mux_server")
	if err != nil {
		return Placement{}, err
	}
	if present := pane != nil; (windowID != nil) != present || (windowName != nil) != present {
		return Placement{}, eventInvalid("member_placements.pane", "unexpected SQLite value")
	}
	return Placement{
		Backend: backend, MuxSession: session, CodingAgent: agent, CreatedAt: created, MuxServer: server,
		MuxWindowID: windowID, MuxWindowName: windowName, MuxPaneID: pane, WindowOrdinal: ordinal, ColumnSide: side,
	}, nil
}

func placementText(stmt *sqlite3.Stmt, column int, field string) (string, error) {
	if stmt.ColumnType(column) != sqlite3.TEXT {
		return "", eventInvalid(field, "unexpected SQLite value")
	}
	text := stmt.ColumnText(column)
	if !utf8.ValidString(text) {
		return "", eventInvalid(field, "not valid UTF-8")
	}
	return text, nil
}

func optionalPlacementText(stmt *sqlite3.Stmt, column int, field string) (*string, error) {
	if stmt.ColumnType(column) == sqlite3.NULL {
		return nil, nil
	}
	text, err := placementText(stmt, column, field)
	if err != nil {
		return nil, err
	}
	return &text, nil
}
