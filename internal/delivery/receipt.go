package delivery

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/v2"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/ncruces/go-sqlite3"
)

type ImmediateRequest struct {
	OperationKey, Kind, Literal string
}

type ImmediateEvidence struct {
	Written   int
	Confirmed bool
	StopCause string
}

type ImmediateReceipt struct {
	InputID int64
	State   string
}

func SubmitImmediate(conn *sqlite3.Conn, owner PreviewOwner, request ImmediateRequest,
	perform func(literal string) (ImmediateEvidence, error)) (ImmediateReceipt, error) {
	if strings.TrimSpace(request.OperationKey) == "" || (request.Kind != "prompt" && request.Kind != "exec") {
		return ImmediateReceipt{}, errors.New("immediate input requires an operation key and prompt or exec kind")
	}
	digest, err := immediateDigest(owner.RunID, request)
	if err != nil {
		return ImmediateReceipt{}, err
	}
	receipt, created, err := reserveImmediate(conn, owner, request, digest, perform != nil)
	if err != nil || !created {
		return receipt, err
	}

	var state string
	var performErr error
	_, err = deliveryTransaction(conn, func() error {
		if _, err := deliveryRecipient(conn, owner, true); err != nil {
			return err
		}
		if err := validateImmediate(conn, owner.RunID, receipt.InputID, request, digest); err != nil {
			return err
		}
		if err := conn.GetInterrupt().Err(); err != nil {
			return err
		}
		evidence, err := perform(request.Literal)
		performErr = err
		state, err = settleImmediate(conn, receipt.InputID, evidence)
		return err
	})
	if err != nil {
		return ImmediateReceipt{}, errors.Join(performErr, err)
	}
	receipt.State = state
	return receipt, performErr
}

func immediateDigest(runID int64, request ImmediateRequest) (string, error) {
	payload, err := json.Marshal(struct {
		Kind    string `json:"kind"`
		Literal string `json:"literal"`
		RunID   int64  `json:"run_id"`
	}{request.Kind, request.Literal, runID})
	if err != nil {
		return "", fmt.Errorf("encode immediate input digest payload: %w", err)
	}
	digest := sha256.Sum256(payload)
	return hex.EncodeToString(digest[:]), nil
}

func reserveImmediate(conn *sqlite3.Conn, owner PreviewOwner, request ImmediateRequest, digest string, hasPerformer bool) (ImmediateReceipt, bool, error) {
	var receipt ImmediateReceipt
	var created bool
	_, err := deliveryTransaction(conn, func() error {
		if _, err := deliveryRecipient(conn, owner, true); err != nil {
			return err
		}
		existing, err := replayImmediate(conn, owner.RunID, request, digest)
		if err != nil || existing.InputID != 0 {
			receipt = existing
			return err
		}
		if !hasPerformer {
			return errors.New("fresh immediate input requires a terminal attempt")
		}
		err = deliveryUpdate(conn, `INSERT INTO member_input_operations
			(run_id, operation_key, kind, payload_digest, state, created_at, updated_at, delivery_method)
			SELECT ?1, ?2, ?3, ?4, 'in_progress', ?5, ?5, 'profile'
			WHERE NOT EXISTS (SELECT 1 FROM member_input_operations
				WHERE run_id=?1 AND state IN ('in_progress', 'uncertain'))`,
			owner.RunID, request.OperationKey, request.Kind, digest, receiptTimestamp())
		if err != nil {
			return err
		}
		if conn.Changes() != 1 {
			return errors.New("immediate input is blocked by an unresolved receipt")
		}
		receipt = ImmediateReceipt{InputID: conn.LastInsertRowID(), State: "in_progress"}
		created = true
		return nil
	})
	if err != nil {
		return ImmediateReceipt{}, false, err
	}
	return receipt, created, nil
}

func replayImmediate(conn *sqlite3.Conn, runID int64, request ImmediateRequest, digest string) (ImmediateReceipt, error) {
	var receipt ImmediateReceipt
	err := deliveryStatement(conn, `SELECT input_id, kind, payload_digest, state FROM member_input_operations
		WHERE run_id=?1 AND operation_key=?2`, func(stmt *sqlite3.Stmt) error {
		if !stmt.Step() {
			return stmt.Err()
		}
		if stmt.ColumnText(1) != request.Kind || stmt.ColumnText(2) != digest {
			return errors.New("conflicting immediate input operation key reuse")
		}
		receipt = ImmediateReceipt{InputID: stmt.ColumnInt64(0), State: stmt.ColumnText(3)}
		if receipt.InputID <= 0 {
			return errors.New("invalid immediate input receipt ID")
		}
		return nil
	}, runID, request.OperationKey)
	return receipt, err
}

func validateImmediate(conn *sqlite3.Conn, runID, inputID int64, request ImmediateRequest, digest string) error {
	return deliveryStatement(conn, `SELECT 1 FROM member_input_operations
		WHERE run_id=?1 AND input_id=?2 AND operation_key=?3 AND kind=?4 AND payload_digest=?5
		AND state='in_progress' AND delivery_method='profile' AND deferred_at IS NULL`, func(stmt *sqlite3.Stmt) error {
		if stmt.Step() {
			return nil
		}
		return errors.Join(stmt.Err(), errors.New("immediate input reservation changed"))
	}, runID, inputID, request.OperationKey, request.Kind, digest)
}

func settleImmediate(conn *sqlite3.Conn, inputID int64, evidence ImmediateEvidence) (string, error) {
	var state string
	var stopCause any
	switch {
	case evidence.Written < 0 || (evidence.Written == 0 && evidence.Confirmed):
		return "", errors.New("inconsistent immediate input terminal evidence")
	case evidence.Confirmed:
		state = "accepted"
	case evidence.Written == 0:
		state = "ready"
	default:
		if evidence.StopCause == "" {
			return "", errors.New("unconfirmed immediate input bytes require a stop cause")
		}
		state = "uncertain"
		stopCause = evidence.StopCause
	}
	err := deliveryUpdate(conn, `UPDATE member_input_operations SET state=?1, updated_at=?2, stop_cause=?3,
		delivery_method=CASE WHEN ?1='ready' THEN NULL ELSE delivery_method END,
		delivery_reason=CASE WHEN ?1='ready' THEN NULL ELSE delivery_reason END
		WHERE input_id=?4 AND state='in_progress'`, state, receiptTimestamp(), stopCause, inputID)
	if err == nil && conn.Changes() != 1 {
		return "", errors.New("immediate input receipt changed during accounting")
	}
	return state, err
}

func receiptTimestamp() string {
	return time.Now().UTC().Format("2006-01-02T15:04:05.000000+00:00")
}
