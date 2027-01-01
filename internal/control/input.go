package control

import (
	"encoding/hex"
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
)

var errInputFields = errors.New("invalid input control fields")

type InputRequest struct {
	Identity        artifact.ControlIdentity `json:"identity"`
	ExpiresAtMonoNS uint64                   `json:"expires_at_mono_ns"`
	Kind            string                   `json:"kind"`
	Action          string                   `json:"action,omitzero"`
	OperationKey    string                   `json:"operation_key,omitzero"`
	Literal         string                   `json:"literal,omitzero"`
	InteractionID   int64                    `json:"interaction_id,omitzero"`
	EventID         int64                    `json:"event_id,omitzero"`
	RequestToken    string                   `json:"request_token,omitzero"`
	Decision        *string                  `json:"decision,omitzero"`
	Choice          *string                  `json:"choice,omitzero"`
	InputID         int64                    `json:"input_id,omitzero"`
	ExpectedState   broker.InputState        `json:"expected_state,omitzero"`
	Disposition     broker.InputDisposition  `json:"disposition,omitzero"`
	EvidenceRef     string                   `json:"evidence_ref,omitzero"`
}

func DecodeInputRequest(body []byte) (InputRequest, error) {
	if len(body) > maxFrameBody {
		return InputRequest{}, errFrameSize
	}
	fields, err := DecodeBody(body)
	if err != nil {
		return InputRequest{}, err
	}
	names, err := inputRequestFields(fields)
	if err != nil || !exactInputFields(fields, "protocol_version identity expires_at_mono_ns kind "+names) {
		return InputRequest{}, errInputFields
	}
	identity, err := decodeLifecycleIdentity(fields["identity"])
	if err != nil || min(identity.FleetID, identity.MemberID, identity.DirectorMemberID, identity.RunID, identity.OwnerEpoch) <= 0 ||
		!validInputNonce(identity.LaunchNonce) {
		return InputRequest{}, errInputFields
	}
	var request InputRequest
	if jsonv2.Unmarshal(body, &request) != nil {
		return InputRequest{}, errInputFields
	}
	request.Identity = identity
	if request.ExpiresAtMonoNS == 0 || !request.validOperation() {
		return InputRequest{}, errInputFields
	}
	return request, nil
}

func validInputNonce(nonce string) bool {
	if len(nonce) != 64 {
		return false
	}
	_, err := hex.DecodeString(nonce)
	return err == nil
}

func inputRequestFields(fields map[string]json.RawMessage) (string, error) {
	switch inputString(fields["kind"]) {
	case "submit_prompt", "submit_exec":
		return "operation_key literal", nil
	case "permission_inspect":
		return "interaction_id event_id", nil
	case "permission_respond":
		if _, ok := fields["decision"]; ok {
			return "interaction_id event_id request_token decision", nil
		}
		return "interaction_id event_id request_token choice", nil
	case "receipt":
		switch inputString(fields["action"]) {
		case "query":
			return "action operation_key", nil
		case "retire":
			return "action input_id", nil
		case "reconcile":
			return "action input_id expected_state disposition evidence_ref", nil
		}
	}
	return "", errInputFields
}

func (request InputRequest) validOperation() bool {
	switch request.Kind {
	case "submit_prompt", "submit_exec":
		return strings.TrimSpace(request.OperationKey) != "" && validInputLine(request.Literal)
	case "permission_inspect":
		return min(request.InteractionID, request.EventID) > 0
	case "permission_respond":
		return min(request.InteractionID, request.EventID) > 0 && validInputToken(request.RequestToken) &&
			validInputAnswer(request.Decision, request.Choice)
	case "receipt":
		switch request.Action {
		case "query":
			return strings.TrimSpace(request.OperationKey) != ""
		case "retire":
			return request.InputID > 0
		case "reconcile":
			return request.InputID > 0 && len(request.EvidenceRef) <= 2048 && validInputLine(request.EvidenceRef) &&
				validReceiptSettlement(request.ExpectedState, request.Disposition)
		}
	}
	return false
}

func validReceiptSettlement(state broker.InputState, disposition broker.InputDisposition) bool {
	switch state {
	case "ready", "in_progress", "accepted", "uncertain", "settled":
	default:
		return false
	}
	switch disposition {
	case "submitted", "not_submitted", "abandoned_uncertain":
		return true
	default:
		return false
	}
}

func validInputLine(value string) bool {
	return strings.TrimSpace(value) != "" &&
		!strings.ContainsFunc(value, func(c rune) bool { return c <= 0x1f || c == 0x7f })
}

func validInputToken(token string) bool {
	return len(token) == 64 && !strings.ContainsFunc(token, func(c rune) bool {
		return (c < '0' || c > '9') && (c < 'a' || c > 'f')
	})
}

func validInputDecision(decision string) bool {
	return decision == "allow" || decision == "deny"
}

func validInputChoice(choice string) bool {
	if len(choice) == 0 || len(choice) > 64 {
		return false
	}
	for part := range strings.SplitSeq(choice, "-") {
		if part == "" || strings.ContainsFunc(part, func(c rune) bool {
			return (c < '0' || c > '9') && (c < 'a' || c > 'z')
		}) {
			return false
		}
	}
	return true
}

func validInputAnswer(decision, choice *string) bool {
	return decision != nil && choice == nil && validInputDecision(*decision) ||
		decision == nil && choice != nil && validInputChoice(*choice)
}

func EncodeInputRequest(request InputRequest) ([]byte, error) {
	body, err := jsonv2.Marshal(struct {
		Version int `json:"protocol_version"`
		InputRequest
	}{Version: 3, InputRequest: request})
	if err != nil {
		return nil, errInputFields
	}
	if _, err := DecodeInputRequest(body); err != nil {
		return nil, err
	}
	return frameBody(body), nil
}

func DispatchInput(frame AdmittedFrame, sample clock.Sample, handle func(InputRequest, time.Time) (InputReply, error)) (InputReply, error) {
	request, err := DecodeInputRequest(frame.Body)
	if err != nil {
		return InputReply{}, err
	}
	deadline, err := clock.Receive(request.ExpiresAtMonoNS, frame.AdmittedAt, sample)
	if err != nil {
		if err.Error() == "input deadline elapsed" {
			return InputReply{}, errDeadline
		}
		return InputReply{}, err
	}
	return handle(request, deadline)
}

func exactInputFields(fields map[string]json.RawMessage, names string) bool {
	required := strings.Fields(names)
	if len(fields) != len(required) {
		return false
	}
	for _, field := range required {
		key, nullable := strings.CutSuffix(field, "?")
		value, ok := fields[key]
		if !ok || !nullable && jsontext.Value(value).Kind() == 'n' || string(value) == "-0" {
			return false
		}
	}
	return true
}

func decodeInputObject(raw []byte, destination any, names string) bool {
	var fields map[string]json.RawMessage
	return jsonv2.Unmarshal(raw, &fields) == nil && exactInputFields(fields, names) &&
		jsonv2.Unmarshal(raw, destination) == nil
}

func inputString(raw []byte) string {
	var value string
	if jsonv2.Unmarshal(raw, &value) != nil {
		return ""
	}
	return value
}
