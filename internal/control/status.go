package control

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"path/filepath"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/storage"
	"golang.org/x/sys/unix"
)

const (
	statusOperation  = "message_delivery_status"
	statusFrameLimit = 8192
	statusBudget     = 150 * time.Millisecond
)

type StatusIdentity struct {
	DatabaseIdentity                         string
	SessionID                                string
	RunnerPID, NativePID                     int64
	RunnerStartIdentity, NativeStartIdentity string
	FleetID, DirectorID                      int64
}

type DirectorDelivery struct {
	State, Reason string
	MessageID     *int64
}

func (delivery DirectorDelivery) Validate() error {
	var exceptionalState string
	switch delivery.Reason {
	case "accounting_pending":
		exceptionalState = "held"
	case "fenced":
		exceptionalState = "unavailable"
	}
	if exceptionalState != "" {
		if delivery.State != exceptionalState {
			return errors.New("Director delivery state and reason disagree")
		}
		if delivery.MessageID == nil || *delivery.MessageID <= 0 {
			return errors.New("exceptional Director delivery requires a positive message ID")
		}
		return nil
	}
	switch delivery.Reason {
	case "ready":
		if delivery.State == "ready" {
			return nil
		}
	case "storage_unavailable":
		if delivery.State == "unavailable" {
			return nil
		}
	case "pane_busy", "draining", "composer_too_small", "paste_disabled", "waiting_for_clear", "composer_busy":
		if delivery.State == "held" {
			return nil
		}
	}
	return errors.New("invalid Director delivery state and reason")
}

type statusWireIdentity struct {
	DatabaseIdentity    jsontext.Value `json:"database_identity"`
	SessionID           *string        `json:"session_id"`
	RunnerPID           *int64         `json:"runner_pid"`
	RunnerStartIdentity *string        `json:"runner_start_identity"`
	NativePID           *int64         `json:"native_pid"`
	NativeStartIdentity *string        `json:"native_start_identity"`
	FleetID             *int64         `json:"fleet_id"`
	DirectorID          *int64         `json:"director_id"`
}

func statusIdentityFields(identity StatusIdentity, database jsontext.Value) statusWireIdentity {
	return statusWireIdentity{
		DatabaseIdentity: database, SessionID: &identity.SessionID,
		RunnerPID: &identity.RunnerPID, RunnerStartIdentity: &identity.RunnerStartIdentity,
		NativePID: &identity.NativePID, NativeStartIdentity: &identity.NativeStartIdentity,
		FleetID: &identity.FleetID, DirectorID: &identity.DirectorID,
	}
}

func (wire statusWireIdentity) matches(identity StatusIdentity, database storage.Identity) (bool, error) {
	wireDatabase, err := decodeStatusDatabase(wire.DatabaseIdentity)
	if err != nil {
		return false, err
	}
	return database.Same(wireDatabase) &&
		wire.SessionID != nil && *wire.SessionID == identity.SessionID &&
		wire.RunnerPID != nil && *wire.RunnerPID == identity.RunnerPID &&
		wire.RunnerStartIdentity != nil && *wire.RunnerStartIdentity == identity.RunnerStartIdentity &&
		wire.NativePID != nil && *wire.NativePID == identity.NativePID &&
		wire.NativeStartIdentity != nil && *wire.NativeStartIdentity == identity.NativeStartIdentity &&
		wire.FleetID != nil && *wire.FleetID == identity.FleetID &&
		wire.DirectorID != nil && *wire.DirectorID == identity.DirectorID, nil
}

func decodeStatusDatabase(raw jsontext.Value) (storage.Identity, error) {
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(raw, &fields); err != nil || len(fields) != 4 ||
		fields["canonical_path"] == nil || fields["instance_id"] == nil ||
		fields["device"] == nil || fields["inode"] == nil {
		return storage.Identity{}, errors.New("invalid Director status database identity")
	}
	return storage.DecodeIdentity(string(raw))
}

func StatusEndpointAddress(identity StatusIdentity) (artifact.Namespace, storage.Identity, string, error) {
	namespace, database, err := statusNamespace(identity)
	if err != nil {
		return artifact.Namespace{}, storage.Identity{}, "", err
	}
	path, err := statusSocketPath(namespace, identity.FleetID)
	return namespace, database, path, err
}

func statusNamespace(identity StatusIdentity) (artifact.Namespace, storage.Identity, error) {
	database, err := decodeStatusDatabase(jsontext.Value(identity.DatabaseIdentity))
	if err != nil {
		return artifact.Namespace{}, storage.Identity{}, err
	}
	namespace, err := artifact.ForDatabase(database)
	return namespace, database, err
}

func statusSocketPath(namespace artifact.Namespace, fleetID int64) (string, error) {
	if fleetID <= 0 {
		return "", errors.New("Director status fleet ID must be positive")
	}
	path := filepath.Join(namespace.NamespaceDir, fmt.Sprintf("d-%d.sock", fleetID))
	if len(path) >= len(unix.RawSockaddrUnix{}.Path) {
		return "", errors.New("Director status socket path exceeds Unix socket path limit")
	}
	return path, nil
}

type statusWireRequest struct {
	Operation string             `json:"op"`
	Identity  statusWireIdentity `json:"identity"`
}

type StatusDecoder struct{ decoder Decoder }

func (d *StatusDecoder) Feed(chunk []byte, observedAt time.Time) ([]byte, error) {
	frames, err := d.decoder.feed(chunk, observedAt, statusFrameLimit)
	if err != nil || len(frames) == 0 {
		return nil, err
	}
	if len(frames) != 1 {
		return nil, errors.New("unexpected multiple Director status requests")
	}
	if err := d.decoder.Finish(); err != nil {
		return nil, err
	}
	return frames[0].Body, nil
}

func DecodeStatusRequest(body []byte, identity StatusIdentity, database storage.Identity) error {
	if !validControlJSON(body) {
		return errMalformedJSON
	}
	var request statusWireRequest
	if err := json.Unmarshal(body, &request, json.RejectUnknownMembers(true)); err != nil {
		return err
	}
	if request.Operation != statusOperation {
		return errors.New("invalid Director status request operation")
	}
	matches, err := request.Identity.matches(identity, database)
	if err != nil {
		return err
	}
	if !matches {
		return errors.New("Director status request identity mismatch")
	}
	return nil
}

func EncodeStatusReply(identity StatusIdentity, database storage.Identity, delivery DirectorDelivery) ([]byte, error) {
	if err := delivery.Validate(); err != nil {
		return nil, err
	}
	raw, err := database.CanonicalJSON()
	if err != nil {
		return nil, err
	}
	body, err := json.Marshal(struct {
		Operation string             `json:"op"`
		Identity  statusWireIdentity `json:"identity"`
		State     string             `json:"delivery_state"`
		Reason    string             `json:"reason"`
		MessageID *int64             `json:"message_id"`
	}{
		Operation: statusOperation,
		Identity:  statusIdentityFields(identity, raw),
		State:     delivery.State,
		Reason:    delivery.Reason,
		MessageID: delivery.MessageID,
	})
	if err != nil {
		return nil, err
	}
	if len(body) > statusFrameLimit {
		return nil, errFrameSize
	}
	return frameBody(body), nil
}

func ProbeStatus(identity StatusIdentity) (DirectorDelivery, error) {
	deadline := time.Now().Add(statusBudget)
	namespace, database, err := statusNamespace(identity)
	if err != nil {
		return DirectorDelivery{}, err
	}
	if err := namespace.Validate(database); err != nil {
		return DirectorDelivery{}, err
	}
	path, err := statusSocketPath(namespace, identity.FleetID)
	if err != nil {
		return DirectorDelivery{}, err
	}
	raw, err := database.CanonicalJSON()
	if err != nil {
		return DirectorDelivery{}, err
	}
	request, err := json.Marshal(statusWireRequest{
		Operation: statusOperation,
		Identity:  statusIdentityFields(identity, raw),
	})
	if err != nil {
		return DirectorDelivery{}, err
	}
	if len(request) > statusFrameLimit {
		return DirectorDelivery{}, errFrameSize
	}
	client, err := Connect(path, deadline)
	if err != nil {
		return DirectorDelivery{}, err
	}
	defer client.Close()
	frame, err := client.ExchangeRaw(request, statusFrameLimit, deadline)
	if err != nil {
		return DirectorDelivery{}, err
	}
	delivery, err := decodeStatusReply(frame.Body, identity, database)
	if err != nil {
		return DirectorDelivery{}, err
	}
	if !time.Now().Before(deadline) {
		return DirectorDelivery{}, errDeadline
	}
	return delivery, nil
}

func decodeStatusReply(body []byte, identity StatusIdentity, database storage.Identity) (DirectorDelivery, error) {
	if !validControlJSON(body) {
		return DirectorDelivery{}, errMalformedJSON
	}
	var reply struct {
		Operation string             `json:"op"`
		Identity  statusWireIdentity `json:"identity"`
		State     *string            `json:"delivery_state"`
		Reason    *string            `json:"reason"`
		MessageID jsontext.Value     `json:"message_id"`
	}
	if err := json.Unmarshal(body, &reply, json.RejectUnknownMembers(true)); err != nil {
		return DirectorDelivery{}, err
	}
	if reply.Operation != statusOperation || reply.State == nil || reply.Reason == nil || reply.MessageID == nil {
		return DirectorDelivery{}, errors.New("invalid Director status reply fields")
	}
	var messageID *int64
	if err := json.Unmarshal(reply.MessageID, &messageID); err != nil {
		return DirectorDelivery{}, err
	}
	matches, err := reply.Identity.matches(identity, database)
	if err != nil {
		return DirectorDelivery{}, err
	}
	if !matches {
		return DirectorDelivery{}, errors.New("Director status reply identity mismatch")
	}
	delivery := DirectorDelivery{State: *reply.State, Reason: *reply.Reason, MessageID: messageID}
	if err := delivery.Validate(); err != nil {
		return DirectorDelivery{}, err
	}
	return delivery, nil
}
