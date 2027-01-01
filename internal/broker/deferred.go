package broker

import (
	"errors"

	"github.com/ncruces/go-sqlite3"
)

type DeferredChangeKind string

const (
	DeferredBegin   DeferredChangeKind = "begin"
	DeferredRequeue DeferredChangeKind = "requeue"
	DeferredSettle  DeferredChangeKind = "settle"
)

type DeferredChange struct {
	Kind   DeferredChangeKind
	Reason string
}

func (change DeferredChange) Matches(prior, current InputOperation) bool {
	expected, err := change.expected(prior)
	if err != nil {
		return false
	}
	expected.UpdatedAt = current.UpdatedAt
	return sameInputOperation(expected, current)
}

func (change DeferredChange) expected(prior InputOperation) (InputOperation, error) {
	switch change.Kind {
	case DeferredBegin:
		if prior.State != "ready" || prior.DeferredAt == nil {
			return InputOperation{}, eventInvalid(inputStateField, "a deferred attempt starts from its queued receipt")
		}
		method := DeliveryMethod("profile")
		prior.State, prior.DeliveryMethod = "in_progress", &method
	case DeferredRequeue:
		if prior.State != "in_progress" {
			return InputOperation{}, eventInvalid(inputStateField, "input state changed")
		}
		prior.State, prior.DeliveryMethod, prior.DeliveryReason = "ready", nil, nil
	case DeferredSettle:
		if prior.State != "ready" && prior.State != "in_progress" {
			return InputOperation{}, eventInvalid(inputStateField, "only a zero-byte deferred input is cancelled")
		}
		if prior.DeferredAt == nil {
			return InputOperation{}, eventInvalid(inputStateField, "deferred input state changed")
		}
		disposition := InputDisposition("not_submitted")
		prior.State, prior.Disposition = "settled", &disposition
		prior.DeliveryMethod, prior.DeliveryReason = nil, &change.Reason
	default:
		return InputOperation{}, eventInvalid(inputStateField, "invalid deferred input transition")
	}
	return prior, nil
}

func (change DeferredChange) Apply(conn *sqlite3.Conn, owner RunOwner, prior InputOperation) (InputOperation, error) {
	var result InputOperation
	err := ownedTransaction(conn, owner, func(run RunRecord) error {
		current, err := getOwnedInput(conn, run.RunID, prior.InputID)
		if err != nil {
			return err
		}
		if !sameInputOperation(current, prior) {
			if !change.Matches(prior, current) {
				return eventInvalid("member_input_operations", "deferred receipt conflicts with its pending transition")
			}
			result = current
			return nil
		}
		if _, err := change.expected(current); err != nil {
			return err
		}
		result, err = change.update(conn, current)
		return err
	})
	if err != nil {
		return InputOperation{}, err
	}
	return result, nil
}

func (change DeferredChange) update(conn *sqlite3.Conn, current InputOperation) (InputOperation, error) {
	stamp := registrationTimestamp()
	var setClause string
	switch change.Kind {
	case DeferredBegin:
		setClause = `state='in_progress', updated_at=?3, delivery_method='profile'`
	case DeferredRequeue:
		setClause = `state='ready', updated_at=?3, delivery_method=NULL, delivery_reason=NULL`
	case DeferredSettle:
		setClause = `state='settled', disposition='not_submitted', updated_at=?3, delivery_method=NULL, delivery_reason=?4`
	default:
		return InputOperation{}, eventInvalid(inputStateField, "invalid deferred input transition")
	}
	return updatePinnedInput(conn, current, setClause, func(stmt *sqlite3.Stmt) error {
		if change.Kind == DeferredSettle {
			return errors.Join(stmt.BindText(3, stamp), stmt.BindText(4, change.Reason))
		}
		return stmt.BindText(3, stamp)
	})
}

func RequeueZeroByteImmediate(conn *sqlite3.Conn, owner RunOwner, prior InputOperation, reason string) (InputOperation, error) {
	var result InputOperation
	err := ownedTransaction(conn, owner, func(run RunRecord) error {
		current, err := getOwnedInput(conn, run.RunID, prior.InputID)
		if err != nil {
			return err
		}
		if !sameInputOperation(current, prior) || current.State != "in_progress" || current.DeferredAt != nil {
			return eventInvalid(inputStateField, "the pinned immediate ordinary attempt must remain unchanged before requeue")
		}
		stamp := registrationTimestamp()
		result, err = updatePinnedInput(conn, current, `state='ready', updated_at=?3, delivery_method=NULL,
			delivery_reason=NULL, deferred_at=?3, defer_reason=?4`, func(stmt *sqlite3.Stmt) error {
			return errors.Join(stmt.BindText(3, stamp), stmt.BindText(4, reason))
		})
		return err
	})
	if err != nil {
		return InputOperation{}, err
	}
	return result, nil
}

func SettleLostDeferredInTransaction(conn *sqlite3.Conn, run RunRecord) error {
	if conn.GetAutocommit() {
		return errors.New("lost queued input settlement requires the recovery transaction")
	}
	if run.OwnerKind != "reconciler" {
		return eventInvalid("owner_kind", "lost queued input settles under reconciler ownership")
	}
	stamp := registrationTimestamp()
	return execStatement(conn, `UPDATE member_input_operations SET state='settled', disposition='not_submitted',
		updated_at=?2, delivery_method=NULL, delivery_reason='runner_lost'
		WHERE run_id=?1 AND state='ready' AND deferred_at IS NOT NULL`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, run.RunID), stmt.BindText(2, stamp))
	})
}

type ChangedQueuedInput struct {
	InputID int64
	State   InputState
}

func FirstChangedQueuedInput(conn *sqlite3.Conn, inputIDs []int64) (*ChangedQueuedInput, error) {
	var first *ChangedQueuedInput
	for _, id := range inputIDs {
		input, err := GetInput(conn, id)
		if err != nil {
			return nil, err
		}
		if first == nil && input.State != "ready" {
			first = &ChangedQueuedInput{InputID: id, State: input.State}
		}
	}
	return first, nil
}

func HasUnresolvedOrdinaryAttempt(conn *sqlite3.Conn, runID int64) (bool, error) {
	rows, err := readRunIDs(conn, `SELECT EXISTS(SELECT 1 FROM member_input_operations
		WHERE run_id=?1 AND kind IN ('prompt','exec') AND state IN ('in_progress','uncertain'))`, runID)
	if err != nil {
		return false, err
	}
	if len(rows) != 1 {
		return false, errors.New("ordinary input existence query must return one row")
	}
	return rows[0] != 0, nil
}

func FirstUncertainOrdinaryInput(conn *sqlite3.Conn, runID int64) (*int64, error) {
	ids, err := readRunIDs(conn, `SELECT input_id FROM member_input_operations
		WHERE run_id=?1 AND state='uncertain' AND kind IN ('prompt','exec') ORDER BY input_id LIMIT 1`, runID)
	if err != nil || len(ids) == 0 {
		return nil, err
	}
	return &ids[0], nil
}
