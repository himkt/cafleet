package broker

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"

	"github.com/ncruces/go-sqlite3"
)

type UnpublishedDeliveryResult struct {
	InputID int64
	Stage   string
	Cause   *StopCause
}

type deliveryStop struct {
	Kind StopCause `json:"kind"`
}

func projectDeliveryWrite(conn *sqlite3.Conn, run RunRecord, transition ObservedTransition, payload *eventPayload) (*ArchiveReason, error) {
	switch transition.Kind {
	case "input_delivery_stalled":
		return projectStalledDelivery(conn, run.RunID, jsontext.Value(transition.CauseJSON), payload)
	case "input_delivery_result":
		repeated, err := projectDeliveryResult(conn, run.RunID, jsontext.Value(transition.CauseJSON), payload)
		if err != nil || !repeated {
			return nil, err
		}
		reason := ArchiveReason("duplicate_delivery")
		return &reason, nil
	default:
		return nil, eventInvalid("kind", "delivery event required")
	}
}

func projectStalledDelivery(conn *sqlite3.Conn, runID int64, raw jsontext.Value, payload *eventPayload) (*ArchiveReason, error) {
	cause, err := eventValue[struct {
		InputID      *int64 `json:"input_id"`
		BlockedBy    *int64 `json:"blocked_by_input_id"`
		WaitingSince string `json:"waiting_since"`
	}](raw, "cause_json")
	if err != nil {
		return nil, err
	}
	if (cause.InputID == nil) == (cause.BlockedBy == nil) {
		return nil, eventInvalid("input_id", "a stalled event names exactly one waiting input or blocker")
	}
	head := cause.InputID != nil
	selected, field := cause.BlockedBy, "blocked_by_input_id"
	if head {
		selected, field = cause.InputID, "input_id"
	}
	prior, err := eventWriteID(conn, `SELECT event_id FROM member_runtime_events
		WHERE run_id=?1 AND kind='input_delivery_stalled' AND json_extract(payload_json,'$.`+field+`')=?2
		ORDER BY event_seq LIMIT 1`, runID, *selected)
	if err != nil {
		return nil, err
	}
	input, err := GetInput(conn, *selected)
	if err != nil {
		return nil, err
	}
	if head && (input.RunID != runID || input.DeferredAt == nil) {
		return nil, eventInvalid(field, "a stalled head is a queued ordinary input of this run")
	}
	if !head && input.RunID != runID {
		return nil, eventInvalid(field, "a stalled blocker is an input of this run")
	}
	payload.InputID = eventInputJSON(cause.InputID)
	payload.BlockedByInputID = eventInputJSON(cause.BlockedBy)
	payload.WaitingSince = &cause.WaitingSince
	if prior != nil {
		reason := ArchiveReason("duplicate_delivery")
		return &reason, nil
	}
	if head && input.State != "ready" {
		reason := ArchiveReason("head_not_ready")
		return &reason, nil
	}
	return nil, nil
}

func projectDeliveryResult(conn *sqlite3.Conn, runID int64, raw jsontext.Value, payload *eventPayload) (bool, error) {
	record, err := eventValue[struct {
		InputID int64         `json:"input_id"`
		Stage   string        `json:"stage"`
		Cause   *deliveryStop `json:"cause"`
	}](raw, "cause_json")
	if err != nil {
		return false, err
	}
	prior, err := committedDeliveryResult(conn, runID, record.InputID)
	if err != nil {
		return false, err
	}
	var delivery DeliveryProjection
	var cause *deliveryStop
	if prior != nil {
		delivery = prior.delivery
		cause = prior.cause
	} else {
		input, err := GetInput(conn, record.InputID)
		if err != nil {
			return false, err
		}
		if input.RunID != runID || input.DeferredAt == nil && input.StopCause == nil {
			return false, eventInvalid("input_id", "delivery results describe this run's deferred or stopped ordinary inputs")
		}
		status, stage, err := input.firstDelivery(record.Stage)
		if err != nil {
			return false, err
		}
		if status == "" {
			return false, eventInvalid("input_id", "the input has no publishable first result")
		}
		if stage != record.Stage {
			return false, eventInvalid("cause_json.stage", "delivery result stage does not match the first result")
		}
		delivery = DeliveryProjection{Status: status, Method: input.DeliveryMethod, Reason: input.DeliveryReason}
		if input.StopCause != nil {
			cause = &deliveryStop{Kind: *input.StopCause}
		}
	}
	if !sameTransitionOptional(record.Cause, cause) {
		return false, eventInvalid("cause_json.cause", "delivery result cause does not match the first result")
	}
	if cause != nil {
		encoded, err := json.Marshal(cause)
		if err != nil {
			return false, err
		}
		payload.Cause = encoded
	}
	payload.InputID, payload.Delivery, payload.Stage = eventInputJSON(&record.InputID), &delivery, record.Stage
	return prior != nil, nil
}

type publishedDeliveryResult struct {
	delivery DeliveryProjection
	stage    string
	cause    *deliveryStop
}

func committedDeliveryResult(conn *sqlite3.Conn, runID, inputID int64) (*publishedDeliveryResult, error) {
	id, err := eventWriteID(conn, `SELECT event_id FROM member_runtime_events
		WHERE run_id=?1 AND kind='input_delivery_result' AND json_extract(payload_json,'$.input_id')=?2
		ORDER BY event_seq LIMIT 1`, runID, inputID)
	if err != nil || id == nil {
		return nil, err
	}
	view, err := GetEvent(conn, *id)
	if err != nil {
		return nil, err
	}
	payload, err := eventValue[eventPayload](jsontext.Value(view.Event.PayloadJSON), "payload_json")
	if err != nil {
		return nil, err
	}
	if payload.Delivery == nil {
		return nil, eventInvalid("payload_json.delivery", "delivery projection required")
	}
	result := publishedDeliveryResult{delivery: *payload.Delivery, stage: payload.Stage}
	if payload.Cause != nil {
		cause, err := eventValue[deliveryStop](payload.Cause, "payload_json.cause")
		if err != nil {
			return nil, err
		}
		result.cause = &cause
	}
	return &result, nil
}

func SubmittedResultCommitted(conn *sqlite3.Conn, input InputOperation) (bool, error) {
	first, err := committedDeliveryResult(conn, input.RunID, input.InputID)
	if err != nil || first == nil {
		return false, err
	}
	if first.stage != "submitted" || first.cause != nil || first.delivery.Status != "submitted" ||
		input.DeferredAt == nil || input.StopCause != nil || input.DeliveryMethod == nil ||
		!equalEventText(first.delivery.Method, input.DeliveryMethod) || !equalEventText(first.delivery.Reason, input.DeliveryReason) {
		return false, eventInvalid("payload_json.delivery", "the first result must record the submitted attempt before reconciliation")
	}
	return true, nil
}

func UnpublishedDeliveryResults(conn *sqlite3.Conn, runID int64) (results []UnpublishedDeliveryResult, err error) {
	if conn.GetAutocommit() {
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				if cleanup := tx.Rollback(); cleanup != nil {
					results = nil
					err = errors.Join(err, databaseError(cleanup))
				}
			}
		}()
	}
	ids, err := readRunIDs(conn, `SELECT input.input_id FROM member_input_operations AS input
		WHERE input.run_id=?1 AND input.kind IN ('prompt','exec')
		  AND (input.deferred_at IS NOT NULL OR input.stop_cause IS NOT NULL)
		  AND NOT EXISTS (
		    SELECT 1 FROM member_runtime_events AS event
		    WHERE event.run_id=input.run_id AND event.kind='input_delivery_result'
		      AND json_extract(event.payload_json,'$.input_id')=input.input_id
		  )
		ORDER BY input.input_id`, runID)
	if err != nil {
		return nil, err
	}
	for _, id := range ids {
		input, err := GetInput(conn, id)
		if err != nil {
			return nil, err
		}
		status, stage, err := input.firstDelivery("unknown")
		if err != nil {
			return nil, err
		}
		if status != "" {
			results = append(results, UnpublishedDeliveryResult{InputID: id, Stage: stage, Cause: input.StopCause})
		}
	}
	return results, nil
}
