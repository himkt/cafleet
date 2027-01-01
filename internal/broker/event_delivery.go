package broker

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"slices"
	"strings"

	"github.com/ncruces/go-sqlite3"
)

type eventDelivery = DeliveryProjection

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
	receipt, err := GetInput(conn, *selected)
	if err != nil {
		return err
	}
	if receipt.RunID != event.runID || input != nil && receipt.DeferredAt == nil {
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
	receipt, err := GetInput(conn, id)
	if err != nil {
		return err
	}
	if receipt.RunID != event.runID || receipt.DeferredAt == nil && receipt.StopCause == nil {
		return eventInvalid("payload_json.input_id", "delivery results describe this run's deferred or stopped ordinary inputs")
	}
	published, err := eventValue[eventDelivery](fields["delivery"], "payload_json.delivery")
	if err != nil {
		return eventInvalid("payload_json.delivery", "delivery projection required")
	}
	var cause *StopCause
	if published.Status == "uncertain" {
		cause = receipt.StopCause
	}
	if err := receipt.verifyPublished(published, stage, cause); err != nil {
		return err
	}
	if cause != nil {
		encoded, err := json.Marshal(struct {
			Kind StopCause `json:"kind"`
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

func (input InputOperation) verifyPublished(published eventDelivery, stage string, cause *StopCause) error {
	selectionMatches := equalEventText(published.Method, input.DeliveryMethod) && equalEventText(published.Reason, input.DeliveryReason)
	status, firstStage, err := input.firstDelivery(stage)
	if err != nil {
		return err
	}
	if status != "" && published.Status == status && stage == firstStage && selectionMatches && equalEventText(cause, input.StopCause) {
		return nil
	}
	if stage == "submitted" && input.State == "settled" && input.EvidenceRef != nil && strings.TrimSpace(*input.EvidenceRef) != "" &&
		input.DeferredAt != nil && input.StopCause == nil && input.DeliveryMethod != nil && published.Status == "submitted" && selectionMatches {
		return nil
	}
	if published.Status == "uncertain" && input.DeferredAt != nil && input.State != "ready" && input.DeliveryMethod != nil && selectionMatches {
		return nil
	}
	if published.Status == "not_submitted" && stage == "zero_bytes" && input.State == "settled" && isEventText(input.Disposition, "not_submitted") {
		delivery := input.Delivery()
		if equalEventText(published.Method, delivery.Method) && equalEventText(published.Reason, delivery.Reason) {
			return nil
		}
	}
	return eventInvalid("payload_json.delivery", "delivery must match the input receipt's settled result")
}

func (input InputOperation) firstDelivery(stage string) (DeliveryStatus, string, error) {
	switch {
	case input.StopCause != nil:
		if input.DeliveryMethod == nil {
			return "", "", eventInvalid("delivery_method", "a stopped attempt retains its selection")
		}
		return "uncertain", stage, nil
	case input.DeferredAt == nil || input.State == "ready":
		return "", "", nil
	case input.State == "accepted" || input.State == "settled" && isEventText(input.Disposition, "submitted"):
		return "submitted", "submitted", nil
	case input.State == "settled" && isEventText(input.Disposition, "not_submitted"):
		if input.DeliveryMethod != nil {
			return "not_submitted", stage, nil
		}
		if input.DeliveryReason == nil {
			if input.EvidenceRef == nil || strings.TrimSpace(*input.EvidenceRef) == "" {
				return "", "", eventInvalid("evidence_ref", "an explicitly cancelled queue entry requires reconciliation evidence")
			}
			return "", "", nil
		}
		if input.EvidenceRef != nil {
			return "", "", eventInvalid("evidence_ref", "automatic cancellation has a delivery reason")
		}
		return "not_submitted", "zero_bytes", nil
	default:
		return "uncertain", stage, nil
	}
}

func equalEventText[T ~string](a, b *T) bool {
	if a == nil {
		return b == nil
	}
	return isEventText(b, *a)
}

func isEventText[T ~string](text *T, want T) bool {
	return text != nil && *text == want
}
