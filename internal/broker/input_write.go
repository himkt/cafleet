package broker

import (
	"crypto/sha256"
	"encoding/hex"
	json "encoding/json/v2"
	"errors"
	"strings"
	"unicode/utf8"

	"github.com/ncruces/go-sqlite3"
)

type NewInput struct {
	OperationKey  string
	Kind          InputKind
	PayloadDigest string
}

type InputReservation struct {
	Input    InputOperation
	Inserted bool
}

const inputStateField = "member_input_operations.state"
const maxUnresolvedInputs = 4096

func InputPayloadDigest(runID int64, kind InputKind, literal string) (string, error) {
	if kind != "prompt" && kind != "exec" {
		return "", eventInvalid("member_input_operations.kind", string(kind))
	}
	payload, err := json.Marshal(struct {
		Kind    InputKind `json:"kind"`
		Literal string    `json:"literal"`
		RunID   int64     `json:"run_id"`
	}{kind, literal, runID})
	if err != nil {
		return "", err
	}
	digest := sha256.Sum256(payload)
	return hex.EncodeToString(digest[:]), nil
}

func FindInput(conn *sqlite3.Conn, runID int64, operationKey string) (input *InputOperation, err error) {
	if conn.GetAutocommit() {
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				if cleanup := tx.Rollback(); cleanup != nil {
					input = nil
					err = errors.Join(err, databaseError(cleanup))
				}
			}
		}()
	}
	id, err := findInputID(conn, runID, operationKey)
	if err != nil || id == nil {
		return nil, err
	}
	found, err := GetInput(conn, *id)
	if err != nil {
		return nil, err
	}
	return &found, nil
}

func findInputID(conn *sqlite3.Conn, runID int64, key string) (_ *int64, err error) {
	stmt, _, err := conn.Prepare(`SELECT input_id FROM member_input_operations WHERE run_id=?1 AND operation_key=?2`)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := errors.Join(stmt.BindInt64(1, runID), stmt.BindText(2, key)); err != nil {
		return nil, databaseError(err)
	}
	if !stmt.Step() {
		return nil, databaseError(stmt.Err())
	}
	id, err := readInt64(stmt, 0)
	if err != nil {
		return nil, err
	}
	return &id, nil
}

func ReserveInputWithProvenance(conn *sqlite3.Conn, owner RunOwner, input NewInput, deferReason *string) (InputReservation, error) {
	if strings.TrimSpace(input.OperationKey) == "" {
		return InputReservation{}, eventInvalid("operation_key", "required nonempty value")
	}
	if len(input.PayloadDigest) != 64 {
		return InputReservation{}, eventInvalid("payload_digest", "invalid hexadecimal identity")
	}
	if _, err := hex.DecodeString(input.PayloadDigest); err != nil {
		return InputReservation{}, eventInvalid("payload_digest", "invalid hexadecimal identity")
	}
	if !utf8.ValidString(input.OperationKey) {
		return InputReservation{}, eventInvalid("operation_key", "valid UTF-8 required")
	}
	var result InputReservation
	err := ownedTransaction(conn, owner, func(run RunRecord) error {
		found, err := FindInput(conn, run.RunID, input.OperationKey)
		if err != nil {
			return err
		}
		if found != nil {
			if found.Kind != input.Kind || found.PayloadDigest != input.PayloadDigest {
				return eventInvalid("operation_key", "conflicting operation key reuse")
			}
			result.Input = *found
			return nil
		}
		if err := requireInputAdmission(conn, run); err != nil {
			return err
		}
		receipt, err := insertInput(conn, run.RunID, input, deferReason)
		if err != nil {
			return err
		}
		result = InputReservation{Input: receipt, Inserted: true}
		return nil
	})
	if err != nil {
		return InputReservation{}, err
	}
	return result, nil
}

func requireInputAdmission(conn *sqlite3.Conn, run RunRecord) error {
	const inactive = "new input requires an active running member"
	if run.Status != "running" {
		return eventInvalid("member_runs.status", inactive)
	}
	fleet, err := RequireFleet(conn, run.FleetID)
	if err != nil {
		return err
	}
	_, memberActive, err := messageMemberFleet(conn, run.MemberID)
	if err != nil {
		return err
	}
	_, directorActive, err := messageMemberFleet(conn, run.DirectorMemberID)
	if err != nil {
		return err
	}
	if fleet.DeletedAt != nil || !memberActive || !directorActive {
		return eventInvalid("member_runs.status", inactive)
	}
	counts, err := readRunIDs(conn, `SELECT COUNT(*) FROM member_input_operations WHERE run_id=?1
		AND (state IN ('in_progress','accepted','uncertain') OR (state='ready' AND deferred_at IS NOT NULL))`, run.RunID)
	if err != nil {
		return err
	}
	if len(counts) != 1 {
		return errors.New("unresolved input count query must return one row")
	}
	if counts[0] >= maxUnresolvedInputs {
		return eventInvalid("member_input_operations", "unresolved input limit reached")
	}
	return nil
}

func insertInput(conn *sqlite3.Conn, runID int64, input NewInput, deferReason *string) (InputOperation, error) {
	stamp := registrationTimestamp()
	state, profile := "in_progress", "profile"
	var method, deferredAt *string
	if deferReason == nil {
		method = &profile
	} else {
		if !utf8.ValidString(*deferReason) {
			return InputOperation{}, eventInvalid("defer_reason", "valid UTF-8 required")
		}
		state, deferredAt = "ready", &stamp
	}
	err := execStatement(conn, `INSERT INTO member_input_operations
		(run_id,operation_key,kind,payload_digest,state,created_at,updated_at,delivery_method,deferred_at,defer_reason)
		VALUES(?1,?2,?3,?4,?5,?6,?6,?7,?8,?9)`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, runID), stmt.BindText(2, input.OperationKey), stmt.BindText(3, string(input.Kind)),
			stmt.BindText(4, input.PayloadDigest), stmt.BindText(5, state), stmt.BindText(6, stamp),
			bindRegistrationText(stmt, 7, method), bindRegistrationText(stmt, 8, deferredAt), bindRegistrationText(stmt, 9, deferReason))
	})
	if err != nil {
		return InputOperation{}, err
	}
	return GetInput(conn, conn.LastInsertRowID())
}

func RecordInputState(conn *sqlite3.Conn, owner RunOwner, inputID int64, expected, next InputState) (InputOperation, error) {
	if expected != "in_progress" || next != "ready" && next != "accepted" {
		return InputOperation{}, eventInvalid(inputStateField, "invalid input transition")
	}
	set := "state=?3, updated_at=?4"
	if next == "ready" {
		set += ", delivery_method=NULL, delivery_reason=NULL"
	}
	return advanceInput(conn, owner, inputID, set, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindText(3, string(next)), stmt.BindText(4, registrationTimestamp()))
	})
}

func RecordInputUncertain(conn *sqlite3.Conn, owner RunOwner, inputID int64, cause StopCause) (InputOperation, error) {
	return advanceInput(conn, owner, inputID, "state='uncertain', updated_at=?3, stop_cause=?4", func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindText(3, registrationTimestamp()), stmt.BindText(4, string(cause)))
	})
}

func advanceInput(conn *sqlite3.Conn, owner RunOwner, inputID int64, setClause string, bind func(*sqlite3.Stmt) error) (InputOperation, error) {
	var result InputOperation
	err := ownedTransaction(conn, owner, func(run RunRecord) error {
		current, err := getOwnedInput(conn, run.RunID, inputID)
		if err != nil {
			return err
		}
		if current.State != "in_progress" {
			return eventInvalid(inputStateField, "input state changed")
		}
		result, err = updatePinnedInput(conn, current, setClause, bind)
		return err
	})
	if err != nil {
		return InputOperation{}, err
	}
	return result, nil
}

func SettleOwnedInputInTransaction(conn *sqlite3.Conn, owner RunOwner, expected InputOperation, disposition InputDisposition, evidenceRef string) (InputOperation, error) {
	if conn.GetAutocommit() {
		return InputOperation{}, eventInvalid("transaction", "input settlement requires an active ownership transaction")
	}
	run, err := ValidateOwner(conn, owner)
	if err != nil {
		return InputOperation{}, err
	}
	current, err := getOwnedInput(conn, run.RunID, expected.InputID)
	if err != nil {
		return InputOperation{}, err
	}
	if !sameInputOperation(current, expected) {
		return InputOperation{}, eventInvalid("input_id", "the pinned input must remain unchanged before reconciliation")
	}
	if strings.TrimSpace(evidenceRef) == "" {
		return InputOperation{}, eventInvalid("evidence_ref", "required nonempty value")
	}
	if !utf8.ValidString(evidenceRef) {
		return InputOperation{}, eventInvalid("evidence_ref", "valid UTF-8 required")
	}
	if current.State == "settled" {
		return InputOperation{}, eventInvalid("state", "settled operations retain their disposition")
	}
	if current.DeferredAt != nil && current.State == "accepted" && disposition != "submitted" {
		committed, err := SubmittedResultCommitted(conn, current)
		if err != nil {
			return InputOperation{}, err
		}
		if !committed {
			return InputOperation{}, eventInvalid("input_id", "the first submitted delivery result must be committed before reconciliation")
		}
	}
	settled := current
	settled.State, settled.Disposition = "settled", &disposition
	if _, err := settled.deliveryProjection(); err != nil {
		return InputOperation{}, err
	}
	return updatePinnedInput(conn, current, "state='settled', disposition=?3, evidence_ref=?4, updated_at=?5", func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindText(3, string(disposition)), stmt.BindText(4, evidenceRef), stmt.BindText(5, registrationTimestamp()))
	})
}

func getOwnedInput(conn *sqlite3.Conn, runID, inputID int64) (InputOperation, error) {
	input, err := GetInput(conn, inputID)
	if err != nil {
		return InputOperation{}, err
	}
	if input.RunID != runID {
		return InputOperation{}, eventInvalid("input_id", "input belongs to another run")
	}
	return input, nil
}

func sameInputOperation(a, b InputOperation) bool {
	return a.InputID == b.InputID && a.RunID == b.RunID && a.OperationKey == b.OperationKey &&
		a.PayloadDigest == b.PayloadDigest && a.Kind == b.Kind && a.State == b.State &&
		a.CreatedAt == b.CreatedAt && a.UpdatedAt == b.UpdatedAt &&
		equalEventText(a.Disposition, b.Disposition) && equalEventText(a.EvidenceRef, b.EvidenceRef) &&
		equalEventText(a.DeliveryMethod, b.DeliveryMethod) && equalEventText(a.DeliveryReason, b.DeliveryReason) &&
		equalEventText(a.DeferredAt, b.DeferredAt) && equalEventText(a.DeferReason, b.DeferReason) &&
		equalEventText(a.StopCause, b.StopCause)
}

// The caller owns the transaction. Bind caller fields at ?3 and above.
func updatePinnedInput(conn *sqlite3.Conn, prior InputOperation, setClause string, bind func(*sqlite3.Stmt) error) (InputOperation, error) {
	if conn.GetAutocommit() {
		return InputOperation{}, eventInvalid("transaction", "input update requires an active ownership transaction")
	}
	current, err := getOwnedInput(conn, prior.RunID, prior.InputID)
	if err != nil {
		return InputOperation{}, err
	}
	if !sameInputOperation(current, prior) {
		return InputOperation{}, eventInvalid(inputStateField, "input CAS failed")
	}
	err = execStatement(conn, "UPDATE member_input_operations SET "+setClause+" WHERE input_id=?1 AND run_id=?2", func(stmt *sqlite3.Stmt) error {
		if err := errors.Join(stmt.BindInt64(1, prior.InputID), stmt.BindInt64(2, prior.RunID)); err != nil {
			return err
		}
		return bind(stmt)
	})
	if err != nil {
		return InputOperation{}, err
	}
	if conn.Changes() != 1 {
		return InputOperation{}, eventInvalid(inputStateField, "input CAS failed")
	}
	return GetInput(conn, prior.InputID)
}
