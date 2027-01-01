package broker

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/ncruces/go-sqlite3"
)

type eventDelivery struct {
	Status string  `json:"status"`
	Method *string `json:"method"`
	Reason *string `json:"reason"`
}

type eventInput struct {
	runID                           int64
	state, kind                     string
	disposition, evidence           *string
	method, reason, deferred, cause *string
}

func (event *eventRecord) verifyDeliveryStall(conn *sqlite3.Conn, fields map[string]jsontext.Value, payload *eventPayload) error {
	input, err := eventOptionalInputID(fields["input_id"], "input_id")
	if err != nil {
		return err
	}
	blocker, err := eventOptionalInputID(fields["blocked_by_input_id"], "blocked_by_input_id")
	if err != nil {
		return err
	}
	if (input == nil) == (blocker == nil) {
		return eventInvalid("input_id", "a stalled event names exactly one waiting input or blocker")
	}
	wait, err := eventValue[string](fields["waiting_since"], "waiting_since")
	if err != nil {
		return err
	}
	if err := eventTimestamp(wait, "waiting_since"); err != nil {
		return err
	}
	selected := input
	if blocker != nil {
		selected = blocker
	}
	receipt, err := getEventInput(conn, *selected)
	if err != nil {
		return err
	}
	if receipt.runID != event.runID || input != nil && receipt.deferred == nil {
		return eventInvalid("input_id", "a stalled event requires a deferred input or a blocker of this run")
	}
	payload.InputID = eventInputJSON(input)
	payload.BlockedByInputID = eventInputJSON(blocker)
	payload.WaitingSince = &wait
	return nil
}

func (event *eventRecord) verifyDeliveryResult(conn *sqlite3.Conn, fields map[string]jsontext.Value, payload *eventPayload) error {
	id, err := eventValue[int64](fields["input_id"], "payload_json.input_id")
	if err != nil || id <= 0 {
		return eventInvalid("payload_json.input_id", "input identity required")
	}
	stage, err := eventValue[string](fields["stage"], "payload_json.stage")
	if err != nil || !slices.Contains([]string{"zero_bytes", "partial", "submitted", "unknown"}, stage) {
		return eventInvalid("payload_json.stage", "delivery result stage required")
	}
	receipt, err := getEventInput(conn, id)
	if err != nil {
		return err
	}
	if receipt.runID != event.runID || receipt.deferred == nil && receipt.cause == nil {
		return eventInvalid("payload_json.input_id", "delivery results describe this run's deferred or stopped ordinary inputs")
	}
	published, err := eventValue[eventDelivery](fields["delivery"], "payload_json.delivery")
	if err != nil {
		return eventInvalid("payload_json.delivery", "delivery projection required")
	}
	var cause *string
	if published.Status == "uncertain" {
		cause = receipt.cause
	}
	if err := receipt.verifyPublished(published, stage, cause); err != nil {
		return err
	}
	if cause != nil {
		encoded, err := json.Marshal(struct {
			Kind string `json:"kind"`
		}{*cause})
		if err != nil {
			return err
		}
		payload.Cause = encoded
	}
	payload.InputID, payload.Delivery, payload.Stage = eventInputJSON(&id), &published, stage
	return nil
}

func eventOptionalInputID(raw jsontext.Value, field string) (*int64, error) {
	if raw.Kind() == 'n' {
		return nil, nil
	}
	id, err := eventValue[int64](raw, field)
	if err != nil || id <= 0 {
		return nil, eventInvalid(field, "positive input identity required")
	}
	return &id, nil
}

func eventInputJSON(id *int64) jsontext.Value {
	if id == nil {
		return jsontext.Value("null")
	}
	return jsontext.Value(eventDecimal(*id))
}

func getEventInput(conn *sqlite3.Conn, id int64) (_ eventInput, err error) {
	const query = `SELECT run_id, state, kind, disposition, evidence_ref,
		delivery_method, delivery_reason, deferred_at, stop_cause
		FROM member_input_operations WHERE input_id=?1`
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return eventInput{}, databaseError(err)
	}
	defer func() { err = errors.Join(err, databaseError(stmt.Close())) }()
	if err := stmt.BindInt64(1, id); err != nil {
		return eventInput{}, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return eventInput{}, databaseError(err)
		}
		return eventInput{}, fmt.Errorf("Input %d not found", id)
	}
	c := eventColumns{stmt: stmt}
	input := eventInput{runID: c.integer(), state: c.text(), kind: c.text(),
		disposition: c.optionalText(), evidence: c.optionalText(), method: c.optionalText(),
		reason: c.optionalText(), deferred: c.optionalText(), cause: c.optionalText()}
	if c.err != nil {
		return eventInput{}, c.err
	}
	if err := input.validate(); err != nil {
		return eventInput{}, err
	}
	return input, nil
}

func (input eventInput) validate() error {
	if input.kind != "prompt" && input.kind != "exec" {
		return eventInvalid("member_input_operations.kind", input.kind)
	}
	if !slices.Contains([]string{"ready", "in_progress", "accepted", "uncertain", "settled"}, input.state) {
		return eventInvalid("member_input_operations.state", input.state)
	}
	if input.disposition != nil && !slices.Contains([]string{"submitted", "not_submitted", "abandoned_uncertain"}, *input.disposition) {
		return eventInvalid("member_input_operations.disposition", *input.disposition)
	}
	if input.cause != nil {
		if !slices.Contains([]string{"interaction_open", "interaction_candidate", "literal_mismatch",
			"composer_clipped", "composer_unreadable", "submit_unconfirmed", "deadline_expired",
			"short_write", "write_failed", "runner_stopped"}, *input.cause) {
			return eventInvalid("member_input_operations.stop_cause", *input.cause)
		}
		if input.state != "uncertain" && input.state != "settled" {
			return eventInvalid("member_input_operations.stop_cause", "a stop cause requires an uncertain or settled input")
		}
	}
	switch {
	case input.state == "ready":
		if input.method == nil && input.reason == nil {
			return nil
		}
		return eventInvalid("member_input_operations.delivery_method", "a ready input has no selected method")
	case input.state == "settled" && isEventText(input.disposition, "not_submitted") && input.method == nil:
		return nil
	case input.state == "settled" && input.disposition == nil:
	case isEventText(input.method, "profile") && input.reason == nil:
		return nil
	}
	return eventInvalid("member_input_operations.delivery_method", "unknown stored delivery combination")
}

func (input eventInput) verifyPublished(published eventDelivery, stage string, cause *string) error {
	selectionMatches := equalEventText(published.Method, input.method) && equalEventText(published.Reason, input.reason)
	status, firstStage, err := input.firstDelivery(stage)
	if err != nil {
		return err
	}
	if status != "" && published.Status == status && stage == firstStage && selectionMatches && equalEventText(cause, input.cause) {
		return nil
	}
	if stage == "submitted" && input.state == "settled" && input.evidence != nil && strings.TrimSpace(*input.evidence) != "" &&
		input.deferred != nil && input.cause == nil && input.method != nil && published.Status == "submitted" && selectionMatches {
		return nil
	}
	if published.Status == "uncertain" && input.deferred != nil && input.state != "ready" && input.method != nil && selectionMatches {
		return nil
	}
	if published.Status == "not_submitted" && stage == "zero_bytes" && input.state == "settled" && isEventText(input.disposition, "not_submitted") {
		reason := input.reason
		if input.method == nil && reason == nil {
			unrecorded := "method_unrecorded"
			reason = &unrecorded
		}
		if equalEventText(published.Method, input.method) && equalEventText(published.Reason, reason) {
			return nil
		}
	}
	return eventInvalid("payload_json.delivery", "delivery must match the input receipt's settled result")
}

func (input eventInput) firstDelivery(stage string) (string, string, error) {
	switch {
	case input.cause != nil:
		if input.method == nil {
			return "", "", eventInvalid("delivery_method", "a stopped attempt retains its selection")
		}
		return "uncertain", stage, nil
	case input.deferred == nil || input.state == "ready":
		return "", "", nil
	case input.state == "accepted" || input.state == "settled" && isEventText(input.disposition, "submitted"):
		return "submitted", "submitted", nil
	case input.state == "settled" && isEventText(input.disposition, "not_submitted"):
		if input.method != nil {
			return "not_submitted", stage, nil
		}
		if input.reason == nil {
			if input.evidence == nil || strings.TrimSpace(*input.evidence) == "" {
				return "", "", eventInvalid("evidence_ref", "an explicitly cancelled queue entry requires reconciliation evidence")
			}
			return "", "", nil
		}
		if input.evidence != nil {
			return "", "", eventInvalid("evidence_ref", "automatic cancellation has a delivery reason")
		}
		return "not_submitted", "zero_bytes", nil
	default:
		return "uncertain", stage, nil
	}
}

func equalEventText(a, b *string) bool {
	if a == nil {
		return b == nil
	}
	return isEventText(b, *a)
}

func isEventText(text *string, want string) bool {
	return text != nil && *text == want
}
