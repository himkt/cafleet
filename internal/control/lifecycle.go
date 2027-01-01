package control

import (
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/host"
)

type LifecycleRequest struct {
	Kind        string
	Identity    artifact.ControlIdentity
	RemainingMS *uint64
	PaneID      *string
}

type PreparedReply struct {
	Identity artifact.ControlIdentity
	Runner   host.ProcessIdentity
}

type StartedReply struct {
	Identity      artifact.ControlIdentity
	Runner, Child host.ProcessIdentity
}

type LifecycleExit struct {
	Kind  string
	Value int32
}

type ShutdownReply struct {
	NativeExit   *LifecycleExit
	CleanupState string
	Diagnostics  []string
}

var errLifecycleFields = errors.New("invalid lifecycle control fields")

// ErrShutdownReply identifies a valid result envelope with a malformed shutdown outcome.
var ErrShutdownReply = errors.New("invalid runner shutdown reply")

func DecodeLifecycleRequest(body []byte) (LifecycleRequest, error) {
	if len(body) > maxFrameBody {
		return LifecycleRequest{}, errFrameSize
	}
	fields, err := DecodeBody(body)
	if err != nil {
		return LifecycleRequest{}, err
	}
	var request LifecycleRequest
	if !decodeLifecycleValue(fields["kind"], &request.Kind) {
		return LifecycleRequest{}, errLifecycleFields
	}
	required := []string{"kind", "protocol_version", "identity"}
	switch request.Kind {
	case "prepare":
		var remaining uint64
		if !decodeLifecycleValue(fields["remaining_ms"], &remaining) {
			return LifecycleRequest{}, errLifecycleFields
		}
		request.RemainingMS = &remaining
		required = append(required, "remaining_ms")
	case "start":
		var pane string
		if !decodeLifecycleValue(fields["pane_id"], &pane) {
			return LifecycleRequest{}, errLifecycleFields
		}
		request.PaneID = &pane
		required = append(required, "pane_id")
	case "health", "shutdown":
	default:
		return LifecycleRequest{}, errLifecycleFields
	}
	if !hasLifecycleFields(fields, required...) {
		return LifecycleRequest{}, errLifecycleFields
	}
	request.Identity, err = decodeLifecycleIdentity(fields["identity"])
	if err != nil {
		return LifecycleRequest{}, err
	}
	return request, nil
}

func hasLifecycleFields(fields map[string]json.RawMessage, names ...string) bool {
	if len(fields) != len(names) {
		return false
	}
	for _, name := range names {
		if _, ok := fields[name]; !ok {
			return false
		}
	}
	return true
}

func decodeLifecycleObject(body []byte, names ...string) (map[string]json.RawMessage, error) {
	var fields map[string]json.RawMessage
	if err := jsonv2.Unmarshal(body, &fields); err != nil || !hasLifecycleFields(fields, names...) {
		return nil, errLifecycleFields
	}
	return fields, nil
}

func decodeLifecycleValue(body []byte, target any) bool {
	// Rust's JSON decoder represents negative zero as floating point.
	return len(body) > 0 && jsontext.Value(body).Kind() != 'n' && string(body) != "-0" &&
		jsonv2.Unmarshal(body, target) == nil
}

func decodeLifecycleIdentity(body []byte) (artifact.ControlIdentity, error) {
	fields, err := decodeLifecycleObject(body, "database_identity_json", "fleet_id", "member_id", "director_member_id", "run_id", "owner_epoch", "launch_nonce")
	if err != nil {
		return artifact.ControlIdentity{}, err
	}
	var identity artifact.ControlIdentity
	identity.DatabaseIdentityJSON = fields["database_identity_json"]
	if _, ok := decodeHealthDatabase(identity.DatabaseIdentityJSON); !ok {
		return artifact.ControlIdentity{}, errors.New("invalid control database identity")
	}
	if !decodeLifecycleValue(fields["fleet_id"], &identity.FleetID) ||
		!decodeLifecycleValue(fields["member_id"], &identity.MemberID) ||
		!decodeLifecycleValue(fields["director_member_id"], &identity.DirectorMemberID) ||
		!decodeLifecycleValue(fields["run_id"], &identity.RunID) ||
		!decodeLifecycleValue(fields["owner_epoch"], &identity.OwnerEpoch) ||
		!decodeLifecycleValue(fields["launch_nonce"], &identity.LaunchNonce) {
		return artifact.ControlIdentity{}, errLifecycleFields
	}
	return identity, nil
}

func decodeRunnerControlResult(body []byte) (json.RawMessage, error) {
	fields, err := DecodeBody(body)
	if err != nil {
		return nil, err
	}
	result, hasResult := fields["result"]
	cause, hasError := fields["error"]
	if hasResult == hasError {
		return nil, errControlFields
	}
	var message string
	if hasError && !decodeLifecycleValue(cause, &message) {
		return nil, errControlFields
	}
	if len(fields) != 2 {
		return nil, errors.New("control object requires its exact fields")
	}
	if hasError {
		return nil, fmt.Errorf("runner control: %s", message)
	}
	return result, nil
}

func (client *Client) exchangeLifecycle(request LifecycleRequest, deadline time.Time) (json.RawMessage, error) {
	body, err := jsonv2.Marshal(struct {
		Kind            string                   `json:"kind"`
		ProtocolVersion uint32                   `json:"protocol_version"`
		Identity        artifact.ControlIdentity `json:"identity"`
		RemainingMS     *uint64                  `json:"remaining_ms,omitzero"`
		PaneID          *string                  `json:"pane_id,omitzero"`
	}{
		Kind: request.Kind, ProtocolVersion: 3, Identity: request.Identity,
		RemainingMS: request.RemainingMS, PaneID: request.PaneID,
	})
	if err != nil {
		return nil, err
	}
	frame, err := client.Exchange(body, deadline)
	if err != nil {
		return nil, err
	}
	return decodeRunnerControlResult(frame.Body)
}

func (client *Client) Prepare(identity artifact.ControlIdentity, remainingMS uint64, deadline time.Time) (PreparedReply, error) {
	result, err := client.exchangeLifecycle(LifecycleRequest{Kind: "prepare", Identity: identity, RemainingMS: &remainingMS}, deadline)
	if err != nil {
		return PreparedReply{}, err
	}
	reply, err := decodeLifecycleLaunch(result, false)
	if err != nil {
		return PreparedReply{}, err
	}
	return PreparedReply{Identity: reply.Identity, Runner: reply.Runner}, nil
}

func (client *Client) Start(identity artifact.ControlIdentity, paneID string, deadline time.Time) (StartedReply, error) {
	result, err := client.exchangeLifecycle(LifecycleRequest{Kind: "start", Identity: identity, PaneID: &paneID}, deadline)
	if err != nil {
		return StartedReply{}, err
	}
	return decodeLifecycleLaunch(result, true)
}

func decodeLifecycleLaunch(result []byte, started bool) (StartedReply, error) {
	names := []string{"identity", "runner"}
	if started {
		names = append(names, "child")
	}
	fields, err := decodeLifecycleObject(result, names...)
	if err != nil {
		return StartedReply{}, err
	}
	identity, err := decodeLifecycleIdentity(fields["identity"])
	if err != nil {
		return StartedReply{}, err
	}
	runner, err := decodeLifecycleProcess(fields["runner"])
	if err != nil {
		return StartedReply{}, err
	}
	reply := StartedReply{Identity: identity, Runner: runner}
	if started {
		reply.Child, err = decodeLifecycleProcess(fields["child"])
		if err != nil {
			return StartedReply{}, err
		}
	}
	return reply, nil
}

func decodeLifecycleProcess(raw []byte) (host.ProcessIdentity, error) {
	fields, err := decodeLifecycleObject(raw, "pid", "start_identity")
	if err != nil {
		return host.ProcessIdentity{}, err
	}
	var process host.ProcessIdentity
	if !decodeLifecycleValue(fields["pid"], &process.PID) ||
		!decodeLifecycleValue(fields["start_identity"], &process.StartIdentity) {
		return host.ProcessIdentity{}, errLifecycleFields
	}
	return process, nil
}

func (client *Client) Shutdown(identity artifact.ControlIdentity, deadline time.Time) (ShutdownReply, error) {
	result, err := client.exchangeLifecycle(LifecycleRequest{Kind: "shutdown", Identity: identity}, deadline)
	if err != nil {
		return ShutdownReply{}, err
	}
	reply, err := decodeShutdownResult(result)
	if err != nil {
		return ShutdownReply{}, fmt.Errorf("%w: %w", ErrShutdownReply, err)
	}
	return reply, nil
}

func decodeShutdownResult(result []byte) (ShutdownReply, error) {
	fields, err := decodeLifecycleObject(result, "native_exit", "cleanup_state", "diagnostics")
	if err != nil {
		return ShutdownReply{}, err
	}
	var reply ShutdownReply
	if !decodeLifecycleValue(fields["cleanup_state"], &reply.CleanupState) ||
		(reply.CleanupState != "complete" && reply.CleanupState != "incomplete") {
		return ShutdownReply{}, errLifecycleFields
	}
	var diagnostics []*string
	if !decodeLifecycleValue(fields["diagnostics"], &diagnostics) {
		return ShutdownReply{}, errLifecycleFields
	}
	reply.Diagnostics = make([]string, len(diagnostics))
	for i, diagnostic := range diagnostics {
		if diagnostic == nil {
			return ShutdownReply{}, errLifecycleFields
		}
		reply.Diagnostics[i] = *diagnostic
	}
	if raw := fields["native_exit"]; jsontext.Value(raw).Kind() != 'n' {
		reply.NativeExit, err = decodeLifecycleExit(raw)
		if err != nil {
			return ShutdownReply{}, err
		}
	}
	return reply, nil
}

func decodeLifecycleExit(raw []byte) (*LifecycleExit, error) {
	var fields map[string]json.RawMessage
	if err := jsonv2.Unmarshal(raw, &fields); err != nil || len(fields) != 1 {
		return nil, errLifecycleFields
	}
	for kind, field := range fields {
		exit := LifecycleExit{Kind: kind}
		if (kind == "Code" || kind == "Signal") && decodeLifecycleValue(field, &exit.Value) {
			return &exit, nil
		}
	}
	return nil, errLifecycleFields
}
