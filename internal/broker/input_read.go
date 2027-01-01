package broker

import (
	"errors"
	"fmt"

	"github.com/ncruces/go-sqlite3"
)

type InputKind string
type InputState string
type InputDisposition string
type DeliveryStatus string
type DeliveryMethod string
type StopCause string

type InputOperation struct {
	InputID, RunID                          int64
	OperationKey, PayloadDigest             string
	Kind                                    InputKind
	State                                   InputState
	CreatedAt, UpdatedAt                    string
	Disposition                             *InputDisposition
	EvidenceRef                             *string
	DeliveryMethod                          *DeliveryMethod
	DeliveryReason, DeferredAt, DeferReason *string
	StopCause                               *StopCause
}

type DeliveryProjection struct {
	Status DeliveryStatus  `json:"status"`
	Method *DeliveryMethod `json:"method"`
	Reason *string         `json:"reason"`
}

func GetInput(conn *sqlite3.Conn, inputID int64) (input InputOperation, err error) {
	if conn.GetAutocommit() {
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				if cleanup := tx.Rollback(); cleanup != nil {
					input = InputOperation{}
					err = errors.Join(err, databaseError(cleanup))
				}
			}
		}()
	}
	input, err = readInput(conn, inputID)
	if err != nil {
		return InputOperation{}, err
	}
	if _, err := GetRun(conn, input.RunID); err != nil {
		return InputOperation{}, err
	}
	if input.StopCause != nil && input.State != "uncertain" && input.State != "settled" {
		return InputOperation{}, eventInvalid("member_input_operations.stop_cause", "a stop cause requires an uncertain or settled input")
	}
	if _, err := input.deliveryProjection(); err != nil {
		return InputOperation{}, err
	}
	return input, nil
}

func readInput(conn *sqlite3.Conn, inputID int64) (input InputOperation, err error) {
	const query = `SELECT input_id, run_id, operation_key, kind, payload_digest, state,
		created_at, updated_at, disposition, evidence_ref, delivery_method, delivery_reason,
		deferred_at, defer_reason, stop_cause FROM member_input_operations WHERE input_id=?1`
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return InputOperation{}, databaseError(err)
	}
	defer func() {
		if cleanup := stmt.Close(); cleanup != nil {
			input = InputOperation{}
			err = errors.Join(err, databaseError(cleanup))
		}
	}()
	if err := stmt.BindInt64(1, inputID); err != nil {
		return InputOperation{}, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return InputOperation{}, databaseError(err)
		}
		return InputOperation{}, fmt.Errorf("Input %d not found", inputID)
	}
	c := eventColumns{stmt: stmt}
	input = InputOperation{
		InputID: c.integer(), RunID: c.integer(), OperationKey: c.text(),
		Kind: eventColumn(&c, inputEnum[InputKind]("kind", "prompt", "exec")), PayloadDigest: c.text(),
		State:     eventColumn(&c, inputEnum[InputState]("state", "ready", "in_progress", "accepted", "uncertain", "settled")),
		CreatedAt: c.text(), UpdatedAt: c.text(),
		Disposition: eventOptionalColumn(&c, inputEnum[InputDisposition]("disposition", "submitted", "not_submitted", "abandoned_uncertain")),
		EvidenceRef: c.optionalText(), DeliveryMethod: eventOptionalColumn(&c, inputEnum[DeliveryMethod]("delivery_method", "profile")),
		DeliveryReason: c.optionalText(), DeferredAt: c.optionalText(), DeferReason: c.optionalText(),
		StopCause: eventOptionalColumn(&c, inputEnum[StopCause]("stop_cause", "interaction_candidate", "interaction_open",
			"deadline_expired", "literal_mismatch", "composer_clipped", "composer_unreadable", "submit_unconfirmed",
			"short_write", "write_failed", "runner_stopped")),
	}
	if c.err != nil {
		return InputOperation{}, c.err
	}
	return input, nil
}

func inputEnum[T ~string](field string, allowed ...T) func(*sqlite3.Stmt, int) (T, error) {
	return func(stmt *sqlite3.Stmt, index int) (T, error) {
		return readRunEnum(stmt, index, "member_input_operations."+field, allowed...)
	}
}

func (input InputOperation) Delivery() DeliveryProjection {
	delivery, err := input.deliveryProjection()
	if err != nil {
		panic(err)
	}
	return delivery
}

func (input InputOperation) deliveryProjection() (DeliveryProjection, error) {
	const methodField = "member_input_operations.delivery_method"
	var delivery DeliveryProjection
	switch {
	case input.State == "ready":
		if input.DeliveryMethod != nil || input.DeliveryReason != nil {
			return DeliveryProjection{}, eventInvalid(methodField, "a ready input has no selected method")
		}
		if input.DeferredAt != nil {
			return DeliveryProjection{Status: "queued", Reason: input.DeferReason}, nil
		}
		reason := "zero_bytes_ready"
		return DeliveryProjection{Status: "held", Reason: &reason}, nil
	case input.State == "in_progress" || input.State == "uncertain" ||
		input.State == "settled" && isEventText(input.Disposition, "abandoned_uncertain"):
		delivery.Status = "uncertain"
	case input.State == "accepted" || input.State == "settled" && isEventText(input.Disposition, "submitted"):
		delivery.Status = "submitted"
	case input.State == "settled" && isEventText(input.Disposition, "not_submitted"):
		delivery.Status = "not_submitted"
		if input.DeliveryMethod == nil {
			delivery.Reason = input.DeliveryReason
			if delivery.Reason == nil {
				reason := "method_unrecorded"
				delivery.Reason = &reason
			}
			return delivery, nil
		}
	default:
		return DeliveryProjection{}, eventInvalid(methodField, "unknown stored delivery combination")
	}
	if !isEventText(input.DeliveryMethod, "profile") || input.DeliveryReason != nil {
		return DeliveryProjection{}, eventInvalid(methodField, "unknown stored delivery combination")
	}
	delivery.Method = input.DeliveryMethod
	return delivery, nil
}
