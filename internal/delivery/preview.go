package delivery

import (
	"errors"
	"fmt"
	"io"
	"strings"

	"github.com/ncruces/go-sqlite3"
)

type PreviewOwner struct {
	RunID, Epoch, PID                         int64
	Kind, StartIdentity, DatabaseIdentityJSON string
}

type PreviewAttempt struct {
	MessageID                            int64
	ReservedAt, AttemptedAt, CompletedAt string
	Literal                              []byte
}

type PreviewResult uint8

const (
	PreviewHeld PreviewResult = iota
	PreviewRecorded
	PreviewPending
	PreviewFenced
	PreviewUncertain
)

type Preview struct {
	conn    *sqlite3.Conn
	owner   PreviewOwner
	pending *previewAccounting
	fenced  bool
}

type previewAccounting struct {
	messageID   int64
	recipient   int64
	reservedAt  string
	completedAt string
}

func NewPreview(conn *sqlite3.Conn, owner PreviewOwner) *Preview {
	return &Preview{conn: conn, owner: owner}
}

func (p *Preview) Deliver(attempt PreviewAttempt, child io.Writer) (PreviewResult, error) {
	if p.fenced {
		return PreviewFenced, nil
	}
	if p.pending != nil {
		return PreviewHeld, nil
	}
	if attempt.MessageID <= 0 || len(attempt.Literal) == 0 || child == nil ||
		strings.TrimSpace(attempt.ReservedAt) == "" || strings.TrimSpace(attempt.AttemptedAt) == "" ||
		strings.TrimSpace(attempt.CompletedAt) == "" {
		return PreviewHeld, errors.New("preview requires a message, literal, writer, and all three timestamps")
	}

	account := previewAccounting{
		messageID: attempt.MessageID, reservedAt: attempt.ReservedAt, completedAt: attempt.CompletedAt,
	}
	reserved, err := p.reserve(&account)
	if err != nil {
		return p.fence(err)
	}
	if !reserved {
		return PreviewHeld, nil
	}

	var result PreviewResult
	var writeErr error
	canRetry, err := deliveryTransaction(p.conn, func() error {
		if err := account.validate(p.conn, p.owner); err != nil {
			return err
		}
		if err := p.conn.GetInterrupt().Err(); err != nil {
			return err
		}
		// The immediate transaction excludes takeover through the synchronous write.
		// The caller holds the pane lock and supplies a deadline-bounded writer.
		accepted, err := child.Write(attempt.Literal)
		writeErr = err
		switch {
		case accepted < 0 || accepted > len(attempt.Literal):
			return fmt.Errorf("preview writer returned invalid byte count %d", accepted)
		case accepted == len(attempt.Literal):
			result = PreviewRecorded
			return account.settle(p.conn, "sent", account.completedAt)
		}
		if writeErr == nil {
			writeErr = io.ErrShortWrite
		}
		if accepted == 0 {
			return account.settle(p.conn, nil, nil)
		}
		result = PreviewUncertain
		return account.settle(p.conn, "uncertain", attempt.AttemptedAt)
	})
	if err != nil {
		if canRetry && result == PreviewRecorded {
			p.pending = &account
			return PreviewPending, writeErr
		}
		return p.fence(errors.Join(writeErr, err))
	}
	return result, writeErr
}

func (p *Preview) reserve(account *previewAccounting) (bool, error) {
	var reserved bool
	canRetry, err := deliveryTransaction(p.conn, func() error {
		recipient, err := deliveryRecipient(p.conn, p.owner, true)
		if err != nil {
			return err
		}
		account.recipient = recipient
		err = deliveryUpdate(p.conn, `UPDATE messages SET preview_reserved_at=?1
			WHERE message_id=?2 AND preview_reserved_at IS NULL AND message_id=(
				SELECT message_id FROM messages WHERE to_member_id=?3 AND status_state='queued'
				ORDER BY preview_reserved_at IS NULL, message_id LIMIT 1)`,
			account.reservedAt, account.messageID, recipient)
		reserved = err == nil && p.conn.Changes() == 1
		return err
	})
	if canRetry {
		return false, nil
	}
	return reserved, err
}

func (p *Preview) RetryAccounting() (PreviewResult, error) {
	if p.fenced {
		return PreviewFenced, nil
	}
	if p.pending == nil {
		return PreviewHeld, nil
	}
	account := p.pending
	canRetry, err := deliveryTransaction(p.conn, func() error {
		if err := account.validate(p.conn, p.owner); err != nil {
			return err
		}
		return account.settle(p.conn, "sent", account.completedAt)
	})
	if canRetry {
		return PreviewPending, nil
	}
	p.pending = nil
	if err != nil {
		return p.fence(err)
	}
	return PreviewRecorded, nil
}

func (p *Preview) fence(err error) (PreviewResult, error) {
	p.fenced = true
	return PreviewFenced, err
}

const previewReservation = `message_id=?1 AND to_member_id=?2 AND status_state='queued' AND preview_reserved_at=?3`

func (a previewAccounting) validate(conn *sqlite3.Conn, owner PreviewOwner) error {
	recipient, err := deliveryRecipient(conn, owner, true)
	if err != nil {
		return err
	}
	if recipient != a.recipient {
		return errors.New("preview run recipient changed")
	}
	return deliveryStatement(conn, `SELECT 1 FROM messages WHERE `+previewReservation, func(stmt *sqlite3.Stmt) error {
		if !stmt.Step() {
			return errors.Join(stmt.Err(), fmt.Errorf("preview reservation for message %d changed", a.messageID))
		}
		return nil
	}, a.messageID, a.recipient, a.reservedAt)
}

func (a previewAccounting) settle(conn *sqlite3.Conn, state, timestamp any) error {
	err := deliveryUpdate(conn, `UPDATE messages SET preview_reserved_at=NULL,
		status_state=coalesce(?4, status_state), status_timestamp=coalesce(?5, status_timestamp)
		WHERE `+previewReservation, a.messageID, a.recipient, a.reservedAt, state, timestamp)
	if err == nil && conn.Changes() != 1 {
		return fmt.Errorf("preview reservation for message %d changed", a.messageID)
	}
	return err
}
