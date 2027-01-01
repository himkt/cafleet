package broker

import (
	"errors"

	"github.com/ncruces/go-sqlite3"
)

type PreviewAttempt struct {
	Recipient, MessageID    int64
	ReservedAt, AttemptedAt string
}

func RetirePreview(conn *sqlite3.Conn, recipient int64, attempt *PreviewAttempt) (_ *int64, err error) {
	stmt, _, err := conn.Prepare(`UPDATE messages SET status_state='uncertain',
		status_timestamp=CASE WHEN message_id=?2 AND preview_reserved_at=?3 THEN ?4 ELSE preview_reserved_at END,
		preview_reserved_at=NULL
		WHERE to_member_id=?1 AND status_state='queued' AND preview_reserved_at IS NOT NULL
		RETURNING message_id`)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	var id *int64
	var reservedAt, attemptedAt *string
	if attempt != nil && attempt.Recipient == recipient {
		id, reservedAt, attemptedAt = &attempt.MessageID, &attempt.ReservedAt, &attempt.AttemptedAt
	}
	if err := errors.Join(stmt.BindInt64(1, recipient), bindEventID(stmt, 2, id),
		bindRegistrationText(stmt, 3, reservedAt), bindRegistrationText(stmt, 4, attemptedAt)); err != nil {
		return nil, databaseError(err)
	}
	if !stmt.Step() {
		return nil, databaseError(stmt.Err())
	}
	retired, err := readInt64(stmt, 0)
	if err != nil {
		return nil, err
	}
	if stmt.Step() {
		return nil, errors.New("preview retirement found multiple reserved messages for one recipient")
	}
	if err := stmt.Err(); err != nil {
		return nil, databaseError(err)
	}
	return &retired, nil
}

func DeleteFleetRows(conn *sqlite3.Conn, fleetID int64) (int, *int64, error) {
	if conn.GetAutocommit() {
		return 0, nil, errors.New("fleet deletion requires a caller-owned transaction")
	}
	fleet, err := RequireFleet(conn, fleetID)
	if err != nil {
		return 0, nil, err
	}
	bindFleet := func(stmt *sqlite3.Stmt) error { return stmt.BindInt64(1, fleetID) }
	if err := execStatement(conn, `UPDATE director_sessions SET fleet_id=NULL,observed_at=NULL,rows=NULL,columns=NULL,
		min_rows=NULL,min_columns=NULL,delivery_state=NULL,reason=NULL,message_id=NULL,
		last_uncertain_at=NULL,last_uncertain_message_id=NULL WHERE fleet_id=?1`, bindFleet); err != nil {
		return 0, nil, err
	}
	var retired *int64
	if conn.Changes() == 1 {
		retired, err = RetirePreview(conn, fleet.DirectorMemberID, nil)
		if err != nil {
			return 0, nil, err
		}
	}
	if err := execStatement(conn, `UPDATE fleets SET deleted_at=?2 WHERE fleet_id=?1 AND deleted_at IS NULL`,
		func(stmt *sqlite3.Stmt) error {
			return errors.Join(bindFleet(stmt), stmt.BindText(2, registrationTimestamp()))
		}); err != nil {
		return 0, nil, err
	}
	if err := execStatement(conn, `UPDATE members SET status='deregistered' WHERE fleet_id=?1 AND status='active'`, bindFleet); err != nil {
		return 0, nil, err
	}
	deregistered := int(conn.Changes())
	if err := execStatement(conn, `DELETE FROM member_placements WHERE member_id IN (SELECT member_id FROM members WHERE fleet_id=?1)`, bindFleet); err != nil {
		return 0, nil, err
	}
	return deregistered, retired, nil
}
