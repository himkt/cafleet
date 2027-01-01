package broker

import (
	"errors"
	"fmt"
	"time"
	"unicode/utf8"

	"github.com/ncruces/go-sqlite3"
)

type Message struct {
	MessageID, FromMemberID, ToMemberID           int64
	CreatedAt, StatusState, StatusTimestamp, Text string
}

const messageColumns = `message_id, from_member_id, to_member_id, created_at, status_state, status_timestamp, text`

func GetMessage(conn *sqlite3.Conn, id int64) (Message, error) {
	return queryMessage(conn, `SELECT `+messageColumns+` FROM messages WHERE message_id=?1`,
		fmt.Errorf("Message %d not found", id), func(stmt *sqlite3.Stmt) error {
			return stmt.BindInt64(1, id)
		})
}

func SendMessage(conn *sqlite3.Conn, from, to int64, text string) (_ Message, err error) {
	tx, err := conn.BeginImmediate()
	if err != nil {
		return Message{}, databaseError(err)
	}
	defer func() {
		if !conn.GetAutocommit() {
			if cleanup := tx.Rollback(); cleanup != nil {
				err = errors.Join(err, fmt.Errorf("failed to roll back message transaction: %w", databaseError(cleanup)))
			}
		}
	}()

	fleetID, active, err := messageMemberFleet(conn, from)
	if err != nil {
		return Message{}, err
	}
	if !active {
		return Message{}, fmt.Errorf("Sender member not found or not active: %d", from)
	}
	if _, err := RequireLiveFleet(conn, fleetID); err != nil {
		return Message{}, err
	}
	recipientFleet, active, err := messageMemberFleet(conn, to)
	if err != nil {
		return Message{}, err
	}
	if !active {
		return Message{}, fmt.Errorf("Destination member not found: %d", to)
	}
	if recipientFleet != fleetID {
		return Message{}, fmt.Errorf("members %d and %d are not in the same fleet.", from, to)
	}
	if !utf8.ValidString(text) {
		return Message{}, errors.New("message text is not valid UTF-8")
	}

	now := time.Now().UTC().Format("2006-01-02T15:04:05.000000+00:00")
	message, err := queryMessage(conn, `INSERT INTO messages
		(from_member_id, to_member_id, created_at, status_state, status_timestamp, text)
		VALUES (?1, ?2, ?3, 'queued', ?3, ?4) RETURNING `+messageColumns,
		errors.New("database error: Query returned no rows"), func(stmt *sqlite3.Stmt) error {
			return errors.Join(stmt.BindInt64(1, from), stmt.BindInt64(2, to), stmt.BindText(3, now), stmt.BindText(4, text))
		})
	if err != nil {
		return Message{}, err
	}
	if err := tx.Commit(); err != nil {
		return Message{}, databaseError(err)
	}
	return message, nil
}

func messageMemberFleet(conn *sqlite3.Conn, id int64) (_ int64, _ bool, err error) {
	stmt, _, err := conn.Prepare(`SELECT fleet_id, status FROM members WHERE member_id=?1`)
	if err != nil {
		return 0, false, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := stmt.BindInt64(1, id); err != nil {
		return 0, false, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return 0, false, databaseError(err)
		}
		return 0, false, nil
	}
	fleetID, err := readInt64(stmt, 0)
	if err != nil {
		return 0, false, err
	}
	active, err := readMemberActive(stmt, 1)
	return fleetID, active, err
}

func queryMessage(conn *sqlite3.Conn, query string, missing error, bind func(*sqlite3.Stmt) error) (_ Message, err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return Message{}, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := bind(stmt); err != nil {
		return Message{}, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return Message{}, databaseError(err)
		}
		return Message{}, missing
	}
	message, err := readMessageRow(stmt)
	if err != nil {
		return Message{}, err
	}
	if stmt.Step() {
		return Message{}, errors.New("message query returned more than one row")
	}
	if err := stmt.Err(); err != nil {
		return Message{}, databaseError(err)
	}
	return message, nil
}

func closeMessageStatement(stmt *sqlite3.Stmt, operation *error) {
	if err := stmt.Close(); err != nil && *operation == nil {
		*operation = databaseError(err)
	}
}

func readMessageRow(stmt *sqlite3.Stmt) (Message, error) {
	var row [7]any
	if err := stmt.Columns(row[:]...); err != nil {
		return Message{}, databaseError(err)
	}
	var message Message
	ids := []*int64{&message.MessageID, &message.FromMemberID, &message.ToMemberID}
	for i, id := range ids {
		value, ok := row[i].(int64)
		if !ok {
			return Message{}, invalidMessageColumn(stmt.ColumnName(i), "unexpected SQLite value")
		}
		*id = value
	}
	fields := []*string{&message.CreatedAt, &message.StatusState, &message.StatusTimestamp, &message.Text}
	for i, field := range fields {
		column := i + len(ids)
		name := stmt.ColumnName(column)
		value, ok := row[column].(string)
		if !ok {
			return Message{}, invalidMessageColumn(name, "unexpected SQLite value")
		}
		if !utf8.ValidString(value) {
			return Message{}, invalidMessageColumn(name, "not valid UTF-8")
		}
		if name == "status_state" {
			switch value {
			case "queued", "sent", "uncertain":
			default:
				return Message{}, invalidMessageColumn(name, value)
			}
		}
		*field = value
	}
	return message, nil
}

func invalidMessageColumn(column, value string) error {
	return fmt.Errorf("invalid stored value for messages.%s: %s", column, value)
}
