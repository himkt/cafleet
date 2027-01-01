package control

import (
	"encoding/json"
	jsonv2 "encoding/json/v2"
	"slices"
	"strings"

	"github.com/himkt/cafleet/internal/broker"
)

type InputReply struct {
	Submission         *InputSubmission
	Inspection         *InputInspection
	PermissionResponse *InputPermissionResponse
	Receipt            *InputReceiptReply
}

type InputSubmission struct {
	Status    string                     `json:"status"`
	InputID   *int64                     `json:"input_id"`
	Stage     string                     `json:"stage"`
	OutputSeq *uint64                    `json:"output_seq"`
	Reason    *string                    `json:"reason"`
	Delivery  *broker.DeliveryProjection `json:"delivery"`
}

type InputReceiptReply struct {
	Status  string `json:"status"`
	InputID *int64 `json:"input_id"`
}

type InputSupportedChoice struct {
	ChoiceID string `json:"choice_id"`
	Label    string `json:"label"`
	Scope    string `json:"scope"`
}

type InputInspection struct {
	EventID            int64                  `json:"event_id"`
	MessageID          int64                  `json:"message_id"`
	MemberID           int64                  `json:"member_id"`
	FleetID            int64                  `json:"fleet_id"`
	DirectorMemberID   int64                  `json:"director_member_id"`
	RunID              int64                  `json:"run_id"`
	OwnerEpoch         int64                  `json:"owner_epoch"`
	InteractionID      int64                  `json:"interaction_id"`
	EpisodeSeq         int64                  `json:"episode_seq"`
	Classification     *string                `json:"classification"`
	Visibility         string                 `json:"visibility"`
	Backend            string                 `json:"backend"`
	NativeVersion      *string                `json:"native_version"`
	AnswerRuleID       *string                `json:"answer_rule_id"`
	AnswerCapability   string                 `json:"answer_capability"`
	CapabilityReason   *string                `json:"capability_reason"`
	SupportedDecisions []string               `json:"supported_decisions"`
	SupportedChoices   []InputSupportedChoice `json:"supported_choices"`
	RequestToken       *string                `json:"request_token"`
	OutputSeq          uint64                 `json:"output_seq"`
	Evidence           json.RawMessage        `json:"evidence"`
}

type InputPermissionResponse struct {
	Status        string  `json:"status"`
	MemberID      int64   `json:"member_id"`
	RunID         int64   `json:"run_id"`
	OwnerEpoch    int64   `json:"owner_epoch"`
	InteractionID int64   `json:"interaction_id"`
	EventID       int64   `json:"event_id"`
	Decision      *string `json:"decision"`
	Choice        *string `json:"choice"`
	Stage         string  `json:"stage"`
	OutputSeq     *uint64 `json:"output_seq"`
	Reason        *string `json:"reason"`
}

type inputReplyWire struct {
	Kind       string                   `json:"kind"`
	Submission *InputSubmission         `json:"submission,omitzero"`
	Inspection *InputInspection         `json:"request,omitzero"`
	Response   *InputPermissionResponse `json:"response,omitzero"`
	Receipt    *InputReceiptReply       `json:"receipt,omitzero"`
}

func DecodeInputReply(body []byte, request InputRequest) (InputReply, error) {
	if len(body) > maxFrameBody {
		return InputReply{}, errFrameSize
	}
	result, err := decodeRunnerControlResult(body)
	if err != nil {
		return InputReply{}, err
	}
	reply, err := decodeInputResult(result)
	if err != nil || !reply.matchesRequest(request) {
		return InputReply{}, errInputFields
	}
	return reply, nil
}

func decodeInputResult(raw []byte) (InputReply, error) {
	var fields map[string]json.RawMessage
	if jsonv2.Unmarshal(raw, &fields) != nil || len(fields) != 2 {
		return InputReply{}, errInputFields
	}
	switch inputString(fields["kind"]) {
	case "submission":
		submission, ok := decodeInputSubmission(fields["submission"])
		if ok {
			return InputReply{Submission: &submission}, nil
		}
	case "inspection":
		inspection, ok := decodeInputInspection(fields["request"])
		if ok {
			return InputReply{Inspection: &inspection}, nil
		}
	case "permission_response":
		var response InputPermissionResponse
		if decodeInputObject(fields["response"], &response,
			"status member_id run_id owner_epoch interaction_id event_id decision? choice? stage output_seq? reason?") &&
			response.valid() {
			return InputReply{PermissionResponse: &response}, nil
		}
	case "receipt":
		var receipt InputReceiptReply
		if decodeInputObject(fields["receipt"], &receipt, "status input_id?") && receipt.valid() {
			return InputReply{Receipt: &receipt}, nil
		}
	}
	return InputReply{}, errInputFields
}

func decodeInputSubmission(data []byte) (InputSubmission, bool) {
	var submission InputSubmission
	var fields map[string]json.RawMessage
	if jsonv2.Unmarshal(data, &fields) != nil ||
		!exactInputFields(fields, "status input_id? stage output_seq? reason? delivery?") ||
		jsonv2.Unmarshal(data, &submission) != nil {
		return submission, false
	}
	if submission.Delivery != nil && !decodeInputObject(fields["delivery"], submission.Delivery, "status method? reason?") {
		return submission, false
	}
	return submission, submission.valid()
}

func decodeInputInspection(data []byte) (InputInspection, bool) {
	const names = "event_id message_id member_id fleet_id director_member_id run_id owner_epoch interaction_id " +
		"episode_seq classification? visibility backend native_version? answer_rule_id? answer_capability " +
		"capability_reason? supported_decisions supported_choices request_token? output_seq evidence"
	var inspection InputInspection
	var fields map[string]json.RawMessage
	if jsonv2.Unmarshal(data, &fields) != nil || !exactInputFields(fields, names) ||
		jsonv2.Unmarshal(data, &inspection) != nil {
		return inspection, false
	}
	var choices []json.RawMessage
	if jsonv2.Unmarshal(fields["supported_choices"], &choices) != nil {
		return inspection, false
	}
	for i, raw := range choices {
		if !decodeInputObject(raw, &inspection.SupportedChoices[i], "choice_id label scope") {
			return inspection, false
		}
	}
	return inspection, inspection.valid()
}

func (reply InputReply) matchesRequest(request InputRequest) bool {
	switch request.Kind {
	case "submit_prompt", "submit_exec":
		return reply.Submission != nil
	case "permission_inspect":
		r := reply.Inspection
		return r != nil && r.EventID == request.EventID && r.InteractionID == request.InteractionID &&
			r.MemberID == request.Identity.MemberID && r.FleetID == request.Identity.FleetID &&
			r.DirectorMemberID == request.Identity.DirectorMemberID &&
			r.RunID == request.Identity.RunID && r.OwnerEpoch == request.Identity.OwnerEpoch
	case "permission_respond":
		r := reply.PermissionResponse
		return r != nil && r.EventID == request.EventID && r.InteractionID == request.InteractionID &&
			r.MemberID == request.Identity.MemberID && r.RunID == request.Identity.RunID &&
			r.OwnerEpoch == request.Identity.OwnerEpoch && equalInputText(r.Decision, request.Decision) &&
			equalInputText(r.Choice, request.Choice)
	case "receipt":
		return reply.Receipt != nil && reply.Receipt.matches(request)
	}
	return false
}

func EncodeInputReply(reply InputReply, cause error) ([]byte, error) {
	if cause != nil {
		body, err := jsonv2.Marshal(struct {
			Version int    `json:"protocol_version"`
			Error   string `json:"error"`
		}{Version: 3, Error: cause.Error()})
		if err != nil {
			return nil, errInputFields
		}
		return EncodeFrame(body)
	}
	result, err := reply.wire()
	if err != nil {
		return nil, err
	}
	body, err := jsonv2.Marshal(struct {
		Version int            `json:"protocol_version"`
		Result  inputReplyWire `json:"result"`
	}{Version: 3, Result: result})
	if err != nil {
		return nil, errInputFields
	}
	return EncodeFrame(body)
}

func (reply InputReply) wire() (inputReplyWire, error) {
	var result inputReplyWire
	if reply.Submission != nil {
		if !reply.Submission.valid() {
			return result, errInputFields
		}
		result.Kind, result.Submission = "submission", reply.Submission
	}
	if reply.Inspection != nil {
		if result.Kind != "" || !reply.Inspection.valid() {
			return result, errInputFields
		}
		result.Kind, result.Inspection = "inspection", reply.Inspection
	}
	if reply.PermissionResponse != nil {
		if result.Kind != "" || !reply.PermissionResponse.valid() {
			return result, errInputFields
		}
		result.Kind, result.Response = "permission_response", reply.PermissionResponse
	}
	if reply.Receipt != nil {
		if result.Kind != "" || !reply.Receipt.valid() {
			return result, errInputFields
		}
		result.Kind, result.Receipt = "receipt", reply.Receipt
	}
	if result.Kind == "" {
		return result, errInputFields
	}
	return result, nil
}

func (submission InputSubmission) valid() bool {
	switch submission.Status {
	case "accepted", "queued", "held", "rejected", "uncertain":
	default:
		return false
	}
	switch submission.Stage {
	case "zero_bytes", "partial", "submitted", "unknown":
	default:
		return false
	}
	if submission.Delivery != nil && !validInputDelivery(*submission.Delivery) ||
		submission.InputID != nil && *submission.InputID <= 0 {
		return false
	}
	queued := submission.Status == "queued"
	if queued != (submission.Delivery != nil && submission.Delivery.Status == "queued") ||
		queued && (submission.Stage != "zero_bytes" || submission.InputID == nil) {
		return false
	}
	if submission.Status == "rejected" && !hasInputReason(submission.Reason) ||
		submission.Status == "accepted" && submission.Reason != nil {
		return false
	}
	if submission.InputID != nil {
		return submission.Delivery != nil
	}
	if submission.Stage != "zero_bytes" || submission.OutputSeq != nil {
		return false
	}
	return submission.Status == "rejected" && submission.Delivery == nil ||
		submission.Status == "held" && submission.Delivery != nil &&
			submission.Delivery.Status == "held" && submission.Delivery.Method == nil &&
			equalInputText(submission.Delivery.Reason, submission.Reason)
}

func validInputDelivery(delivery broker.DeliveryProjection) bool {
	switch delivery.Status {
	case "submitted", "queued", "held", "uncertain", "not_submitted", "not_applicable":
		return delivery.Method == nil || *delivery.Method == "profile"
	default:
		return false
	}
}

func (inspection InputInspection) valid() bool {
	if min(inspection.EventID, inspection.MessageID, inspection.MemberID, inspection.FleetID,
		inspection.DirectorMemberID, inspection.RunID, inspection.OwnerEpoch, inspection.InteractionID,
		inspection.EpisodeSeq) <= 0 || inspection.RequestToken != nil && !validInputToken(*inspection.RequestToken) {
		return false
	}
	switch inspection.Visibility {
	case "visible", "obscured", "not_visible", "unknown":
	default:
		return false
	}
	if inspection.Classification != nil {
		switch *inspection.Classification {
		case "permission_request", "question", "unknown_interaction":
		default:
			return false
		}
	}
	if inspection.AnswerCapability != "tested" && inspection.AnswerCapability != "unknown" {
		return false
	}
	previous := -1
	for _, decision := range inspection.SupportedDecisions {
		position := slices.Index([]string{"allow", "deny"}, decision)
		if position <= previous {
			return false
		}
		previous = position
	}
	if len(inspection.SupportedChoices) != 0 && (len(inspection.SupportedDecisions) != 0 ||
		inspection.Classification == nil || *inspection.Classification != "question") {
		return false
	}
	choices := make(map[string]struct{}, len(inspection.SupportedChoices))
	for _, choice := range inspection.SupportedChoices {
		if _, duplicate := choices[choice.ChoiceID]; duplicate || !validInputChoice(choice.ChoiceID) ||
			choice.Scope != "single_request" && choice.Scope != "persistent" {
			return false
		}
		choices[choice.ChoiceID] = struct{}{}
	}
	if broker.ValidateEvidence(inspection.Evidence) != nil {
		return false
	}
	var evidence struct {
		ScreenSeq uint64 `json:"screen_seq"`
	}
	return jsonv2.Unmarshal(inspection.Evidence, &evidence) == nil && evidence.ScreenSeq == inspection.OutputSeq
}

func (response InputPermissionResponse) valid() bool {
	if min(response.MemberID, response.RunID, response.OwnerEpoch, response.InteractionID, response.EventID) <= 0 ||
		!validInputAnswer(response.Decision, response.Choice) {
		return false
	}
	switch response.Status {
	case "accepted":
		return response.Stage == "submitted"
	case "held", "rejected":
		return response.Stage == "zero_bytes" && hasInputReason(response.Reason)
	case "uncertain":
		return hasInputReason(response.Reason) &&
			(response.Stage == "partial" || response.Stage == "submitted" || response.Stage == "unknown")
	}
	return false
}

func (receipt InputReceiptReply) valid() bool {
	switch receipt.Status {
	case "missing":
		return receipt.InputID == nil
	case "present", "retired", "settled":
		return receipt.InputID != nil && *receipt.InputID > 0
	}
	return false
}

func (receipt InputReceiptReply) matches(request InputRequest) bool {
	switch request.Action {
	case "query":
		return receipt.Status == "missing" || receipt.Status == "present"
	case "retire":
		return receipt.Status == "retired" && receipt.InputID != nil && *receipt.InputID == request.InputID
	case "reconcile":
		return receipt.Status == "settled" && receipt.InputID != nil && *receipt.InputID == request.InputID
	}
	return false
}

func equalInputText(a, b *string) bool {
	return a == nil && b == nil || a != nil && b != nil && *a == *b
}

func hasInputReason(reason *string) bool {
	return reason != nil && strings.TrimSpace(*reason) != ""
}
