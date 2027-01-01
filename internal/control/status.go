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

func (wire statusWireIdentity) matches(identity StatusIdentity) bool {
	return wire.SessionID != nil && *wire.SessionID == identity.SessionID &&
		wire.RunnerPID != nil && *wire.RunnerPID == identity.RunnerPID &&
		wire.RunnerStartIdentity != nil && *wire.RunnerStartIdentity == identity.RunnerStartIdentity &&
		wire.NativePID != nil && *wire.NativePID == identity.NativePID &&
		wire.NativeStartIdentity != nil && *wire.NativeStartIdentity == identity.NativeStartIdentity &&
		wire.FleetID != nil && *wire.FleetID == identity.FleetID &&
		wire.DirectorID != nil && *wire.DirectorID == identity.DirectorID
}

func decodeStatusDatabase(raw jsontext.Value) (storage.Identity, error) {
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(raw, &fields); err != nil || len(fields) != 4 {
		return storage.Identity{}, errors.New("invalid Director status database identity")
	}
	return storage.DecodeIdentity(string(raw))
}

func ProbeStatus(identity StatusIdentity) (DirectorDelivery, error) {
	deadline := time.Now().Add(statusBudget)
	database, err := decodeStatusDatabase(jsontext.Value(identity.DatabaseIdentity))
	if err != nil {
		return DirectorDelivery{}, err
	}
	namespace, err := artifact.ForDatabase(database)
	if err != nil {
		return DirectorDelivery{}, err
	}
	if err := namespace.Validate(database); err != nil {
		return DirectorDelivery{}, err
	}
	if identity.FleetID <= 0 {
		return DirectorDelivery{}, errors.New("Director status fleet ID must be positive")
	}
	path := filepath.Join(namespace.NamespaceDir, fmt.Sprintf("d-%d.sock", identity.FleetID))
	if len(path) >= len(unix.RawSockaddrUnix{}.Path) {
		return DirectorDelivery{}, errors.New("Director status socket path exceeds Unix socket path limit")
	}
	raw, err := database.CanonicalJSON()
	if err != nil {
		return DirectorDelivery{}, err
	}
	request, err := json.Marshal(struct {
		Operation string             `json:"op"`
		Identity  statusWireIdentity `json:"identity"`
	}{
		Operation: statusOperation,
		Identity: statusWireIdentity{
			DatabaseIdentity: raw, SessionID: &identity.SessionID,
			RunnerPID: &identity.RunnerPID, RunnerStartIdentity: &identity.RunnerStartIdentity,
			NativePID: &identity.NativePID, NativeStartIdentity: &identity.NativeStartIdentity,
			FleetID: &identity.FleetID, DirectorID: &identity.DirectorID,
		},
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
	replyDatabase, err := decodeStatusDatabase(reply.Identity.DatabaseIdentity)
	if err != nil {
		return DirectorDelivery{}, err
	}
	if !database.Same(replyDatabase) || !reply.Identity.matches(identity) {
		return DirectorDelivery{}, errors.New("Director status reply identity mismatch")
	}
	delivery := DirectorDelivery{State: *reply.State, Reason: *reply.Reason, MessageID: messageID}
	if err := delivery.Validate(); err != nil {
		return DirectorDelivery{}, err
	}
	return delivery, nil
}
