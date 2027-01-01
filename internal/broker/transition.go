package broker

import (
	"crypto/sha256"
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/ncruces/go-sqlite3"
)

type ObservedTransition struct {
	RunID, EventSeq int64
	EpisodeSeq      *int64
	Kind            RuntimeEventKind
	Classification  *InteractionClass
	ObservedAt      string
	EvidenceJSON    json.RawMessage
	CloseReason     *InteractionCloseReason
	CauseJSON       json.RawMessage
}

type evidenceIdentity struct {
	Backend       string  `json:"backend"`
	NativeVersion *string `json:"native_version"`
	RuleID        string  `json:"rule_id"`
	ScreenSeq     uint64  `json:"screen_seq"`
}

func MetadataEvidence(raw json.RawMessage) (json.RawMessage, error) {
	fields, err := eventObject(jsontext.Value(raw), "evidence")
	if err != nil {
		return nil, err
	}
	for _, key := range [...]string{"backend", "native_version", "rule_id", "screen_seq"} {
		if fields[key] == nil {
			return nil, eventInvalid(key, "required evidence field")
		}
	}
	backend, err := eventValue[string](fields["backend"], "backend")
	if err != nil || !boundedEvidenceText(backend) {
		return nil, eventInvalid("backend", "bounded evidence identity required")
	}
	rule, err := eventValue[string](fields["rule_id"], "rule_id")
	if err != nil || !boundedEvidenceText(rule) {
		return nil, eventInvalid("rule_id", "bounded evidence identity required")
	}
	var version *string
	if err := jsonv2.Unmarshal(fields["native_version"], &version); err != nil || !boundedEvidenceVersion(version) {
		return nil, eventInvalid("native_version", "nullable bounded string required")
	}
	seq, err := eventValue[uint64](fields["screen_seq"], "screen_seq")
	if err != nil {
		return nil, eventInvalid("screen_seq", "nonnegative sequence required")
	}
	return encodeTransitionEvidence(evidenceIdentity{backend, version, rule, seq})
}

func ScreenEvidence(backend string, nativeVersion *string, ruleID string, screenSeq uint64) (json.RawMessage, error) {
	if !boundedEvidenceText(backend) {
		return nil, eventInvalid("backend", "bounded evidence identity required")
	}
	if !boundedEvidenceText(ruleID) {
		return nil, eventInvalid("rule_id", "bounded evidence identity required")
	}
	if !boundedEvidenceVersion(nativeVersion) {
		return nil, eventInvalid("native_version", "nullable bounded string required")
	}
	return encodeTransitionEvidence(evidenceIdentity{backend, nativeVersion, ruleID, screenSeq})
}

func boundedEvidenceText(text string) bool {
	return len(text) > 0 && len(text) <= 256 && utf8.ValidString(text)
}

func boundedEvidenceVersion(version *string) bool {
	return version == nil || len(*version) <= 256 && utf8.ValidString(*version)
}

func encodeTransitionEvidence(identity evidenceIdentity) (json.RawMessage, error) {
	encoded, err := jsonv2.Marshal(identity)
	if err != nil {
		return nil, err
	}
	digest := sha256.Sum256(encoded)
	return fmt.Appendf(encoded[:len(encoded)-1], `,"evidence_digest":"%x"}`, digest), nil
}

func RunEvidence(run RunRecord, ruleID string, screenSeq uint64) (json.RawMessage, error) {
	return ScreenEvidence(run.Backend, run.NativeVersion, ruleID, screenSeq)
}

func ValidateEvidence(evidence json.RawMessage) error {
	return validateEventEvidence(jsontext.Value(evidence), nil)
}

func ValidateTransition(run RunRecord, transition ObservedTransition) error {
	if transition.RunID != run.RunID || transition.EventSeq <= 0 {
		return eventInvalid("event_seq", "run or sequence mismatch")
	}
	if err := eventTimestamp(transition.ObservedAt, "observed_at"); err != nil {
		return err
	}
	if err := validateEventEvidence(jsontext.Value(transition.EvidenceJSON), &run.Backend); err != nil {
		return err
	}
	kind := string(transition.Kind)
	if !slices.Contains(eventKinds, kind) {
		return eventInvalid("member_runtime_events.kind", kind)
	}
	if (transition.EpisodeSeq == nil) != (transition.Classification == nil) {
		return eventInvalid("episode_seq", "episode and classification must be paired")
	}
	if transition.EpisodeSeq != nil && *transition.EpisodeSeq <= 0 {
		return eventInvalid("episode_seq", "positive episode required")
	}
	interactive := kind == "interaction_opened" || kind == "interaction_closed"
	if interactive && transition.EpisodeSeq == nil {
		return eventInvalid("episode_seq", "interactive transition requires episode")
	}
	if (kind == "interaction_closed") != (transition.CloseReason != nil) {
		return eventInvalid("close_reason", "closure reason must match closure event")
	}
	if transition.CloseReason != nil && !validTransitionClose(*transition.CloseReason) {
		return eventInvalid("member_interactions.close_reason", string(*transition.CloseReason))
	}
	if !interactive && transition.EpisodeSeq != nil {
		return eventInvalid("episode_seq", "run-level events have no interaction")
	}
	if interactive {
		switch class := *transition.Classification; class {
		case "permission_request", "question", "unknown_interaction":
		default:
			return eventInvalid("member_interactions.classification", string(class))
		}
		if transition.CauseJSON != nil {
			return eventInvalid("cause_json", "screen events carry only post-policy screen evidence")
		}
		return nil
	}
	cause := jsontext.Value(transition.CauseJSON)
	switch kind {
	case "input_delivery_result":
		return validateTransitionDelivery(cause)
	case "input_delivery_stalled":
		return validateTransitionStall(cause)
	default:
		return validateEventCause(kind, cause)
	}
}

func validTransitionClose(reason InteractionCloseReason) bool {
	switch reason {
	case "not_visible", "superseded", "process_exited", "monitor_lost":
		return true
	default:
		return false
	}
}

func validateTransitionDelivery(raw jsontext.Value) error {
	cause, err := eventObject(raw, "cause_json")
	if err != nil {
		return eventInvalid("cause_json", "delivery result record required")
	}
	kind, kindErr := eventValue[string](cause["kind"], "cause_json.kind")
	id, idErr := eventValue[int64](cause["input_id"], "input_id")
	stage, stageErr := eventValue[string](cause["stage"], "stage")
	allowed := [...]string{"kind", "input_id", "stage", "cause"}
	validStage := stage == "zero_bytes" || stage == "partial" || stage == "submitted" || stage == "unknown"
	if kindErr != nil || idErr != nil || stageErr != nil || kind != "input_delivery_result" ||
		id <= 0 || !validStage || !eventFieldsAllowed(cause, allowed[:]) {
		return eventInvalid("cause_json", "a delivery result names its input and its stage")
	}
	if rawCause, ok := cause["cause"]; ok {
		uncertain, err := eventObject(rawCause, "cause_json.cause")
		if err != nil || len(uncertain) != 1 || !validTransitionStop(uncertain["kind"]) {
			return eventInvalid("cause_json.cause.kind", "a delivery result cause is a recorded uncertain cause")
		}
	}
	return nil
}

func validTransitionStop(raw jsontext.Value) bool {
	kind, err := eventValue[StopCause](raw, "cause_json.cause.kind")
	if err != nil {
		return false
	}
	switch kind {
	case "interaction_candidate", "interaction_open", "deadline_expired", "literal_mismatch", "composer_clipped", "composer_unreadable",
		"submit_unconfirmed", "short_write", "write_failed", "runner_stopped":
		return true
	default:
		return false
	}
}

func validateTransitionStall(raw jsontext.Value) error {
	cause, err := eventObject(raw, "cause_json")
	if err != nil || len(cause) != 4 || cause["kind"] == nil || cause["input_id"] == nil ||
		cause["blocked_by_input_id"] == nil || cause["waiting_since"] == nil {
		return eventInvalid("cause_json", "stalled delivery record required")
	}
	kind, kindErr := eventValue[string](cause["kind"], "cause_json.kind")
	input, inputErr := eventOptionalInputID(cause["input_id"], "input_id")
	blocker, blockerErr := eventOptionalInputID(cause["blocked_by_input_id"], "blocked_by_input_id")
	if kindErr != nil || kind != "input_delivery_stalled" || inputErr != nil || blockerErr != nil || (input == nil) == (blocker == nil) {
		return eventInvalid("cause_json", "a stalled record names exactly one waiting input or blocker and its wait start")
	}
	stamp, err := eventValue[string](cause["waiting_since"], "waiting_since")
	if err != nil {
		return eventInvalid("waiting_since", "timestamp required")
	}
	return eventTimestamp(stamp, "waiting_since")
}

func LatestEventSeq(conn *sqlite3.Conn, runID int64) (_ *int64, err error) {
	stmt, _, err := conn.Prepare(`SELECT MAX(event_seq) FROM member_runtime_events WHERE run_id=?1`)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := stmt.BindInt64(1, runID); err != nil {
		return nil, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return nil, databaseError(err)
		}
		return nil, errors.New("latest event sequence query returned no row")
	}
	if stmt.ColumnType(0) == sqlite3.NULL {
		return nil, nil
	}
	sequence, err := readInt64(stmt, 0)
	if err != nil {
		return nil, err
	}
	return &sequence, nil
}

func OriginalTransition(view RuntimeEventView) (ObservedTransition, error) {
	event := view.Event
	fields, err := eventObject(jsontext.Value(event.PayloadJSON), "payload_json")
	if err != nil {
		return ObservedTransition{}, err
	}
	if fields["evidence"] == nil {
		return ObservedTransition{}, eventInvalid("evidence", "required evidence field")
	}
	transition := ObservedTransition{RunID: event.RunID, EventSeq: event.EventSeq, Kind: event.Kind,
		ObservedAt: event.ObservedAt, EvidenceJSON: json.RawMessage(fields["evidence"])}
	if interaction := view.Interaction; interaction != nil {
		episode, class := interaction.EpisodeSeq, interaction.Classification
		transition.EpisodeSeq, transition.Classification = &episode, &class
	}
	if raw := fields["close_reason"]; raw != nil && raw.Kind() != 'n' {
		reason, err := eventValue[InteractionCloseReason](raw, "close_reason")
		if err != nil {
			return ObservedTransition{}, eventInvalid("close_reason", "string required")
		}
		if !validTransitionClose(reason) {
			return ObservedTransition{}, eventInvalid("member_interactions.close_reason", string(reason))
		}
		transition.CloseReason = &reason
	}
	transition.CauseJSON, err = originalTransitionCause(event.Kind, fields)
	if err != nil {
		return ObservedTransition{}, err
	}
	return transition, nil
}

func originalTransitionCause(kind RuntimeEventKind, fields map[string]jsontext.Value) (json.RawMessage, error) {
	var raw jsontext.Value
	var err error
	switch kind {
	case "input_delivery_result":
		raw, err = jsonv2.Marshal(struct {
			Kind    RuntimeEventKind `json:"kind"`
			InputID jsontext.Value   `json:"input_id"`
			Stage   jsontext.Value   `json:"stage"`
			Cause   jsontext.Value   `json:"cause,omitzero"`
		}{kind, fields["input_id"], fields["stage"], fields["cause"]})
		if err == nil {
			err = validateTransitionDelivery(raw)
		}
	case "input_delivery_stalled":
		if fields["input_id"] == nil || fields["blocked_by_input_id"] == nil || fields["waiting_since"] == nil {
			return nil, eventInvalid("cause_json", "stalled delivery record required")
		}
		raw, err = jsonv2.Marshal(struct {
			Kind             RuntimeEventKind `json:"kind"`
			InputID          jsontext.Value   `json:"input_id"`
			BlockedByInputID jsontext.Value   `json:"blocked_by_input_id"`
			WaitingSince     jsontext.Value   `json:"waiting_since"`
		}{kind, fields["input_id"], fields["blocked_by_input_id"], fields["waiting_since"]})
		if err == nil {
			err = validateTransitionStall(raw)
		}
	default:
		raw = fields["cause"]
		if raw != nil && sameEventJSON(raw, jsontext.Value("null")) {
			raw = nil
		}
	}
	return json.RawMessage(raw), err
}

const diagnosticTextLimit = 512

func diagnosticControl(r rune) bool { return r <= 0x1f || r == 0x7f }

func IsDiagnosticText(text string) bool {
	return text != "" && len(text) <= diagnosticTextLimit && utf8.ValidString(text) && strings.TrimSpace(text) == text &&
		!strings.ContainsFunc(text, diagnosticControl)
}

func DiagnosticText(message string) string {
	text := strings.TrimSpace(strings.Map(func(r rune) rune {
		if diagnosticControl(r) {
			return ' '
		}
		return r
	}, message))
	if len(text) > diagnosticTextLimit {
		end := diagnosticTextLimit
		for !utf8.RuneStart(text[end]) {
			end--
		}
		text = strings.TrimRightFunc(text[:end], unicode.IsSpace)
	}
	if !IsDiagnosticText(text) {
		panic("a runner diagnostic is a non-empty error message")
	}
	return text
}

func EventRejectedTransition(run RunRecord, rejected ObservedTransition, screenSeq uint64, cause error, observedAt string) (ObservedTransition, error) {
	if cause == nil {
		panic("an event rejection requires an error")
	}
	evidence, err := RunEvidence(run, "runner-lifecycle", screenSeq)
	if err != nil {
		return ObservedTransition{}, err
	}
	encoded, err := jsonv2.Marshal(struct {
		Kind               string           `json:"kind"`
		RejectedKind       RuntimeEventKind `json:"rejected_kind"`
		RejectedObservedAt string           `json:"rejected_observed_at"`
		Error              string           `json:"error"`
	}{"event_rejected", rejected.Kind, rejected.ObservedAt, DiagnosticText(cause.Error())})
	if err != nil {
		return ObservedTransition{}, err
	}
	return ObservedTransition{RunID: rejected.RunID, EventSeq: rejected.EventSeq, Kind: "runner_degraded",
		ObservedAt: observedAt, EvidenceJSON: evidence, CauseJSON: encoded}, nil
}

func IsEventRejection(transition ObservedTransition) bool {
	if transition.Kind != "runner_degraded" || transition.CauseJSON == nil {
		return false
	}
	fields, err := eventObject(jsontext.Value(transition.CauseJSON), "cause_json")
	if err != nil {
		return false
	}
	kind, err := eventValue[string](fields["kind"], "cause_json.kind")
	return err == nil && kind == "event_rejected"
}
