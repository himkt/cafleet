package runner

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

var (
	errPreviewAssociation = errors.New("runtime event association could not be verified")
	errPreviewBinding     = errors.New("preview owner or placement changed")
	errPreviewHead        = errors.New("queued preview head changed")
	errPreviewReservation = errors.New("preview reservation changed")
)

type previewHead struct {
	message    broker.Message
	event      *int64
	reservedAt string
}

func (head *previewHead) matches(other *previewHead) bool {
	return head != nil && other != nil && head.message == other.message &&
		(head.event == nil && other.event == nil || head.event != nil && other.event != nil && *head.event == *other.event)
}

func (p *Preview) selectHead() (*previewHead, error) {
	const query = `SELECT message_id, preview_reserved_at FROM messages WHERE to_member_id=?1 AND status_state='queued'
		ORDER BY preview_reserved_at IS NULL, message_id LIMIT 1`
	var head previewHead
	var id int64
	if err := previewStatement(p.conn, query, func(stmt *sqlite3.Stmt) error {
		if !stmt.Step() {
			return stmt.Err()
		}
		id = stmt.ColumnInt64(0)
		if id <= 0 || stmt.ColumnType(0) != sqlite3.INTEGER {
			return errors.New("invalid queued preview message ID")
		}
		switch stmt.ColumnType(1) {
		case sqlite3.NULL:
		case sqlite3.TEXT:
			head.reservedAt = stmt.ColumnText(1)
			if head.reservedAt == "" {
				return errors.New("empty preview reservation timestamp")
			}
		default:
			return errors.New("invalid preview reservation timestamp")
		}
		return nil
	}, p.options.RecipientID); err != nil || id == 0 {
		return nil, err
	}
	message, err := broker.GetMessage(p.conn, id)
	if err != nil {
		return nil, err
	}
	event, err := broker.VerifiedMessageEventID(p.conn, message)
	if err != nil {
		return nil, fmt.Errorf("%w: %w", errPreviewAssociation, err)
	}
	head.message, head.event = message, event
	return &head, nil
}

func (p *Preview) reserve(head *previewHead, stamp string) error {
	current, err := p.selectHead()
	if err != nil {
		return err
	}
	if !head.matches(current) || current.reservedAt != "" {
		return errPreviewHead
	}
	return p.updatePreview(`UPDATE messages SET preview_reserved_at=?3
		WHERE message_id=?1 AND to_member_id=?2 AND status_state='queued' AND preview_reserved_at IS NULL`,
		head.message.MessageID, p.options.RecipientID, stamp)
}

func (p *Preview) confirmReservation(slot *previewSlot) error {
	head, err := p.selectHead()
	if err != nil {
		return err
	}
	if !slot.head.matches(head) || head.reservedAt != slot.attempt.ReservedAt {
		return errPreviewReservation
	}
	return nil
}

func (p *Preview) settle(slot *previewSlot, state, stamp string) error {
	return p.updatePreview(`UPDATE messages SET preview_reserved_at=NULL, status_state=?4,
		status_timestamp=CASE WHEN ?4='queued' THEN status_timestamp ELSE ?5 END
		WHERE message_id=?1 AND to_member_id=?2 AND status_state='queued' AND preview_reserved_at=?3`,
		slot.attempt.MessageID, slot.attempt.Recipient, slot.attempt.ReservedAt, state, stamp)
}

func (p *Preview) confirmRecorded(slot *previewSlot) (bool, error) {
	message, err := broker.GetMessage(p.conn, slot.attempt.MessageID)
	if err != nil {
		return false, err
	}
	expected := slot.head.message
	expected.StatusState, expected.StatusTimestamp = "sent", slot.completedAt
	return message == expected, nil
}

func (p *Preview) updatePreview(query string, args ...any) error {
	return previewStatement(p.conn, query, func(stmt *sqlite3.Stmt) error {
		if err := stmt.Exec(); err != nil {
			return err
		}
		if p.conn.Changes() != 1 {
			return errPreviewReservation
		}
		return nil
	}, args...)
}

func previewStatement(conn *sqlite3.Conn, query string, work func(*sqlite3.Stmt) error, args ...any) (err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	for i, arg := range args {
		switch value := arg.(type) {
		case int64:
			err = stmt.BindInt64(i+1, value)
		case string:
			err = stmt.BindText(i+1, value)
		default:
			return fmt.Errorf("unsupported preview SQL argument type %T", arg)
		}
		if err != nil {
			return err
		}
	}
	return work(stmt)
}

func (p *Preview) previewTransaction(deadline time.Time, pane *panelock.PaneLock, work func() error) error {
	if !p.conn.GetAutocommit() {
		return errors.New("preview requires an idle SQLite connection")
	}
	return storage.WithBudget(p.conn, deadline, func() (err error) {
		var tx sqlite3.Txn
		if pane == nil {
			tx = p.conn.Begin()
		} else {
			tx, err = p.conn.BeginImmediate()
			if err != nil {
				return err
			}
		}
		defer func() {
			if !p.conn.GetAutocommit() {
				if rollbackErr := tx.Rollback(); rollbackErr != nil {
					err = errors.Join(err, fmt.Errorf("rollback preview transaction: %w", rollbackErr))
				}
			}
		}()
		if pane != nil {
			if err := p.validatePreview(pane, deadline); err != nil {
				return err
			}
		}
		if err := work(); err != nil {
			return err
		}
		return tx.Commit()
	})
}

func (p *Preview) validatePreview(pane *panelock.PaneLock, deadline time.Time) error {
	if err := pane.ValidateBinding(p.options.DatabaseURL, p.target); err != nil {
		return err
	}
	valid, err := p.options.Validate(p.conn)
	if err != nil {
		return err
	}
	if !valid {
		return errPreviewBinding
	}
	return p.checkPreviewDeadline(deadline)
}

func (p *Preview) checkPreviewDeadline(deadline time.Time) error {
	if !p.options.Now().Before(deadline) {
		return context.DeadlineExceeded
	}
	return p.conn.GetInterrupt().Err()
}

func transientPreviewStorage(err error) bool {
	return errors.Is(err, sqlite3.BUSY) || errors.Is(err, sqlite3.LOCKED) ||
		errors.Is(err, sqlite3.INTERRUPT) || errors.Is(err, context.DeadlineExceeded) ||
		errors.Is(err, context.Canceled)
}

func previewStamp(now time.Time) string {
	return now.UTC().Format("2006-01-02T15:04:05.000000+00:00")
}
