package broker

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/ncruces/go-sqlite3"
)

// Field order is part of the serialized inbox message.
type eventPayload struct {
	ID               int64          `json:"event_id"`
	RunID            int64          `json:"run_id"`
	Sequence         int64          `json:"event_seq"`
	MemberID         int64          `json:"member_id"`
	FleetID          int64          `json:"fleet_id"`
	DirectorID       int64          `json:"director_member_id"`
	Kind             string         `json:"kind"`
	InteractionID    *int64         `json:"interaction_id"`
	Classification   *string        `json:"classification"`
	ObservedAt       string         `json:"observed_at"`
	Source           string         `json:"source"`
	Evidence         jsontext.Value `json:"evidence"`
	CloseReason      *string        `json:"close_reason,omitzero"`
	Cause            jsontext.Value `json:"cause,omitzero"`
	InputID          jsontext.Value `json:"input_id,omitzero"`
	BlockedByInputID jsontext.Value `json:"blocked_by_input_id,omitzero"`
	WaitingSince     *string        `json:"waiting_since,omitzero"`
	Delivery         *eventDelivery `json:"delivery,omitzero"`
	Stage            string         `json:"stage,omitzero"`
	Action           *eventAction   `json:"director_action"`
}

type eventAction struct {
	Kind        string   `json:"kind"`
	Instruction string   `json:"instruction"`
	InspectArgv []string `json:"inspect_argv"`
}

var eventKinds = []string{
	"interaction_opened", "interaction_closed", "input_delivery_result", "input_delivery_stalled",
	"runner_degraded", "runner_lost", "runner_exited",
}

func (event *eventRecord) verifyPayload(conn *sqlite3.Conn, path string) ([]byte, error) {
	if event.sequence <= 0 {
		return nil, eventInvalid("event_seq", "run or sequence mismatch")
	}
	if !slices.Contains(eventKinds, event.kind) {
		return nil, eventInvalid("member_runtime_events.kind", event.kind)
	}
	if err := eventTimestamp(event.observedAt, "observed_at"); err != nil {
		return nil, err
	}
	fields, err := eventObject(jsontext.Value(event.payload), "payload_json")
	if err != nil {
		return nil, err
	}
	payload := eventPayload{
		ID: event.id, RunID: event.runID, Sequence: event.sequence, MemberID: event.memberID,
		FleetID: event.fleetID, DirectorID: event.directorID, Kind: event.kind,
		InteractionID: event.interactionID, ObservedAt: event.observedAt,
		Source: "runner_lifecycle", Evidence: fields["evidence"],
	}
	if err := validateEventEvidence(payload.Evidence, &event.backend); err != nil {
		return nil, err
	}
	cause := fields["cause"]
	switch event.kind {
	case "interaction_opened", "interaction_closed":
		if err := event.verifyInteraction(&payload); err != nil {
			return nil, err
		}
	case "input_delivery_result":
		if err := event.verifyDeliveryResult(conn, fields, &payload); err != nil {
			return nil, err
		}
	case "input_delivery_stalled":
		if err := event.verifyDeliveryStall(conn, fields, &payload); err != nil {
			return nil, err
		}
	default:
		if err := validateEventCause(event.kind, cause); err != nil {
			return nil, err
		}
		payload.Cause = cause
	}
	if payload.Source == "runner_lifecycle" && event.interaction != nil {
		return nil, eventInvalid("episode_seq", "run-level events have no interaction")
	}
	payload.Action = event.action(&payload, path)
	encoded, err := json.Marshal(payload)
	if err != nil {
		return nil, err
	}
	if !sameEventJSON(jsontext.Value(event.payload), encoded) {
		return nil, eventInvalid("payload_json", "stored payload does not match its event")
	}
	return encoded, nil
}

func (event *eventRecord) verifyInteraction(payload *eventPayload) error {
	i := event.interaction
	if i == nil || i.episode <= 0 {
		return eventInvalid("episode_seq", "interactive transition requires a positive episode")
	}
	if !slices.Contains([]string{"permission_request", "question", "unknown_interaction"}, i.class) {
		return eventInvalid("member_interactions.classification", i.class)
	}
	if err := validateEventEvidence(jsontext.Value(i.evidence), nil); err != nil {
		return err
	}
	payload.Classification = &i.class
	payload.Source = "runner_screen"
	if event.kind == "interaction_opened" {
		if i.opened != event.observedAt || !sameEventJSON(jsontext.Value(i.evidence), payload.Evidence) {
			return eventInvalid("interaction_id", "event facts must match the linked interaction")
		}
		return nil
	}
	if i.closed == nil || *i.closed != event.observedAt || i.reason == nil {
		return eventInvalid("interaction_id", "event facts must match the linked interaction")
	}
	if !slices.Contains([]string{"not_visible", "superseded", "process_exited", "monitor_lost"}, *i.reason) {
		return eventInvalid("member_interactions.close_reason", *i.reason)
	}
	payload.CloseReason = i.reason
	return nil
}

func (event *eventRecord) action(payload *eventPayload, path string) *eventAction {
	var action eventAction
	switch event.kind {
	case "interaction_opened":
		switch *payload.Classification {
		case "permission_request":
			action.Kind = "review_permission_request"
		case "question":
			action.Kind = "review_question"
		default:
			return nil
		}
		action.Instruction = "Verify the event and inspect the current request under the Director's approval policy."
		action.InspectArgv = []string{"cafleet", "permission", "inspect", eventDecimal(*event.interactionID),
			"--event-id", eventDecimal(event.id), "--from-member-id", eventDecimal(event.directorID)}
	case "input_delivery_stalled":
		if payload.BlockedByInputID.Kind() == 'n' {
			action.Kind = "review_stalled_delivery"
			action.Instruction = "Verify the editor before resuming delivery."
			action.InspectArgv = []string{"cafleet", "member", "capture", eventDecimal(event.memberID)}
		} else {
			action.Kind = "reconcile_uncertain_input"
			action.Instruction = "Inspect the uncertain input and the member's pane before reconciliation."
			action.InspectArgv = []string{"cafleet", "input", "show", string(payload.BlockedByInputID)}
		}
	default:
		return nil
	}
	action.InspectArgv = append(action.InspectArgv, "--json", "--database-url", "sqlite:///"+path)
	return &action
}

func eventDecimal(id int64) string {
	return strconv.FormatInt(id, 10)
}

func validateEventEvidence(raw jsontext.Value, expectedBackend *string) error {
	fields, err := eventObject(raw, "evidence_json")
	if err != nil {
		return err
	}
	if len(fields) != 5 || fields["backend"] == nil || fields["native_version"] == nil ||
		fields["rule_id"] == nil || fields["screen_seq"] == nil || fields["evidence_digest"] == nil {
		return eventInvalid("evidence_json", "metadata evidence has exactly its identity fields and digest")
	}
	backend, err := eventValue[string](fields["backend"], "backend")
	if err != nil || len(backend) == 0 || len(backend) > 256 {
		return eventInvalid("backend", "bounded evidence identity required")
	}
	rule, err := eventValue[string](fields["rule_id"], "rule_id")
	if err != nil || len(rule) == 0 || len(rule) > 256 {
		return eventInvalid("rule_id", "bounded evidence identity required")
	}
	var version *string
	if err := json.Unmarshal(fields["native_version"], &version); err != nil || version != nil && len(*version) > 256 {
		return eventInvalid("native_version", "nullable bounded string required")
	}
	seq, err := eventValue[uint64](fields["screen_seq"], "screen_seq")
	if err != nil {
		return eventInvalid("screen_seq", "nonnegative sequence required")
	}
	identity := struct {
		Backend string  `json:"backend"`
		Version *string `json:"native_version"`
		Rule    string  `json:"rule_id"`
		Seq     uint64  `json:"screen_seq"`
	}{backend, version, rule, seq}
	encoded, err := json.Marshal(identity)
	if err != nil {
		return err
	}
	digest := sha256.Sum256(encoded)
	stored, err := eventValue[string](fields["evidence_digest"], "evidence_digest")
	if err != nil || stored != hex.EncodeToString(digest[:]) {
		return eventInvalid("evidence_digest", "evidence digest mismatch")
	}
	if expectedBackend != nil && backend != *expectedBackend {
		return eventInvalid("evidence.backend", "backend mismatch")
	}
	return nil
}

var eventStamp = regexp.MustCompile(`^[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt ][0-2][0-9]:[0-5][0-9]:([0-5][0-9]|60)(\.[0-9]+)?([Zz]|[+−-][0-2][0-9]:[0-5][0-9])$`)

func eventTimestamp(value, field string) error {
	if !eventStamp.MatchString(value) || value[11:13] > "23" {
		return eventInvalid(field, "RFC 3339 timestamp required")
	}
	if zone := value[len(value)-1]; zone != 'z' && zone != 'Z' && value[len(value)-5:len(value)-3] > "23" {
		return eventInvalid(field, "RFC 3339 timestamp required")
	}
	if _, err := time.Parse(time.DateOnly, value[:10]); err != nil {
		return eventInvalid(field, "RFC 3339 timestamp required")
	}
	return nil
}

func validateEventCause(kind string, raw jsontext.Value) error {
	cause, err := eventObject(raw, "cause_json")
	if err != nil {
		return eventInvalid("cause_json", "typed lifecycle cause required")
	}
	causeKind, err := eventValue[string](cause["kind"], "cause_json.kind")
	if err != nil {
		return err
	}
	allowed := []string{"kind"}
	switch {
	case kind == "runner_exited" && causeKind == "native_exit":
		allowed = append(allowed, "exit_code", "exit_signal")
		if cause["exit_code"].Kind() != '0' && cause["exit_signal"].Kind() != '0' {
			return eventInvalid("cause_json", "actual native exit status required")
		}
	case kind == "runner_lost" && (causeKind == "monitor_lost" || causeKind == "runtime_path_missing"):
	case kind == "runner_degraded" && slices.Contains([]string{"storage_pressure", "storage_recovered", "observer_error"}, causeKind):
		allowed = append(allowed, "gap_count", "gap_started_at", "gap_ended_at")
	case kind == "runner_degraded" && causeKind == "event_rejected":
		return validateEventRejection(cause)
	default:
		return eventInvalid("cause_json.kind", "cause does not match lifecycle event")
	}
	for field, value := range cause {
		if !slices.Contains(allowed, field) {
			return eventInvalid("cause_json", "unknown lifecycle cause field")
		}
		if value.Kind() == 'n' || field == "kind" {
			continue
		}
		switch field {
		case "exit_code", "exit_signal", "gap_count":
			if _, err := eventValue[int64](value, field); err != nil {
				return eventInvalid(field, "nullable integer required")
			}
		default:
			stamp, err := eventValue[string](value, field)
			if err != nil {
				return eventInvalid(field, "timestamp string required")
			}
			if err := eventTimestamp(stamp, field); err != nil {
				return err
			}
		}
	}
	return nil
}

func validateEventRejection(cause map[string]jsontext.Value) error {
	if len(cause) != 4 || cause["rejected_kind"] == nil || cause["rejected_observed_at"] == nil || cause["error"] == nil {
		return eventInvalid("cause_json", "an event_rejected cause has exactly its rejected kind, time and error")
	}
	kind, err := eventValue[string](cause["rejected_kind"], "cause_json.rejected_kind")
	if err != nil || !slices.Contains(eventKinds, kind) {
		return eventInvalid("cause_json.rejected_kind", "a runtime event kind required")
	}
	stamp, err := eventValue[string](cause["rejected_observed_at"], "cause_json.rejected_observed_at")
	if err != nil {
		return err
	}
	if err := eventTimestamp(stamp, "cause_json.rejected_observed_at"); err != nil {
		return err
	}
	text, err := eventValue[string](cause["error"], "cause_json.error")
	if err != nil || len(text) == 0 || len(text) > 512 || strings.TrimSpace(text) != text ||
		strings.ContainsFunc(text, func(r rune) bool { return r <= 0x1f || r == 0x7f }) {
		return eventInvalid("cause_json.error", "a sanitized diagnostic text required")
	}
	return nil
}
