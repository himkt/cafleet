package control

import (
	"bytes"
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"strings"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
)

var (
	errHealthResponse = errors.New("invalid runner health response")
	errControlFields  = errors.New("invalid control fields")
)

type ControlIdentity struct {
	DatabaseIdentityJSON json.RawMessage `json:"database_identity_json"`
	FleetID              int64           `json:"fleet_id"`
	MemberID             int64           `json:"member_id"`
	DirectorMemberID     int64           `json:"director_member_id"`
	RunID                int64           `json:"run_id"`
	OwnerEpoch           int64           `json:"owner_epoch"`
	LaunchNonce          string          `json:"launch_nonce"`
}

func controlIdentityFromRun(run broker.RunRecord) ControlIdentity {
	return ControlIdentity{
		DatabaseIdentityJSON: json.RawMessage(run.DatabaseIdentityJSON),
		FleetID:              run.FleetID,
		MemberID:             run.MemberID,
		DirectorMemberID:     run.DirectorMemberID,
		RunID:                run.RunID,
		OwnerEpoch:           run.OwnerEpoch,
		LaunchNonce:          run.LaunchNonce,
	}
}

type HealthSnapshot struct {
	Identity        ControlIdentity
	Runner          host.ProcessIdentity
	Child           *host.ProcessIdentity
	OutputSeq       uint64
	Observation     *ObservationHealth
	MessageDelivery *MessageDelivery
}

type ObservationHealth struct {
	Visibility       string        `json:"visibility"`
	Eligibility      string        `json:"eligibility"`
	Degraded         bool          `json:"degraded"`
	Diagnostic       *string       `json:"diagnostic"`
	WriterDiagnostic *string       `json:"writer_diagnostic"`
	PendingCount     uint64        `json:"pending_count"`
	GapCount         uint64        `json:"gap_count"`
	GapOpenSince     *string       `json:"gap_open_since"`
	Geometry         *PaneGeometry `json:"geometry"`
}

type PaneGeometry struct {
	Rows         uint16 `json:"rows"`
	Columns      uint16 `json:"columns"`
	MinRows      uint16 `json:"min_rows"`
	MinColumns   uint16 `json:"min_columns"`
	BelowMinimum bool   `json:"below_minimum"`
}

type MessageDelivery struct {
	State     string `json:"state"`
	MessageID int64  `json:"message_id"`
}

func DecodeHealth(body []byte, run broker.RunRecord) (HealthSnapshot, error) {
	fields, err := DecodeBody(body)
	if err != nil {
		return HealthSnapshot{}, err
	}
	result, hasResult := fields["result"]
	cause, hasError := fields["error"]
	if hasResult == hasError {
		return HealthSnapshot{}, errControlFields
	}
	var message string
	if hasError && (jsontext.Value(cause).Kind() != '"' || jsonv2.Unmarshal(cause, &message) != nil) {
		return HealthSnapshot{}, errControlFields
	}
	if len(fields) != 2 {
		return HealthSnapshot{}, errors.New("control object requires its exact fields")
	}
	if hasError {
		return HealthSnapshot{}, fmt.Errorf("runner control: %s", message)
	}
	snapshot, identity, err := decodeHealthResult(result)
	if err != nil {
		return HealthSnapshot{}, err
	}
	if err := snapshot.validate(run, identity); err != nil {
		return HealthSnapshot{}, err
	}
	return snapshot, nil
}

type healthResultWire struct {
	Identity        jsontext.Value `json:"identity"`
	Runner          jsontext.Value `json:"runner"`
	Child           jsontext.Value `json:"child"`
	OutputSeq       uint64         `json:"output_seq"`
	Observation     jsontext.Value `json:"observation"`
	MessageDelivery jsontext.Value `json:"message_delivery"`
}

func decodeHealthResult(raw []byte) (HealthSnapshot, storage.Identity, error) {
	var wire healthResultWire
	var snapshot HealthSnapshot
	var database storage.Identity
	if !decodeOrderedHealth(raw, &wire, "identity runner child? output_seq observation? message_delivery?") ||
		!decodeOrderedHealth(wire.Identity, &snapshot.Identity, "database_identity_json fleet_id member_id director_member_id run_id owner_epoch launch_nonce") {
		return snapshot, database, errHealthResponse
	}
	database, ok := decodeHealthDatabase(snapshot.Identity.DatabaseIdentityJSON)
	if !ok {
		return snapshot, database, errHealthResponse
	}
	runner, ok := decodeHealthProcess(wire.Runner)
	if !ok {
		return snapshot, database, errHealthResponse
	}
	snapshot.Runner = runner
	snapshot.OutputSeq = wire.OutputSeq
	if wire.Child.Kind() != 'n' {
		child, ok := decodeHealthProcess(wire.Child)
		if !ok {
			return snapshot, database, errHealthResponse
		}
		snapshot.Child = &child
	}
	if wire.Observation.Kind() != 'n' {
		observation, ok := decodeHealthObservation(wire.Observation)
		if !ok {
			return snapshot, database, errHealthResponse
		}
		snapshot.Observation = &observation
	}
	if wire.MessageDelivery.Kind() != 'n' {
		var delivery MessageDelivery
		if !decodeOrderedHealth(wire.MessageDelivery, &delivery, "state message_id") ||
			delivery.State != "accounting_pending" && delivery.State != "fenced" {
			return snapshot, database, errHealthResponse
		}
		snapshot.MessageDelivery = &delivery
	}
	return snapshot, database, nil
}

func decodeOrderedHealth(raw []byte, destination any, names string) bool {
	decoder := jsontext.NewDecoder(bytes.NewReader(raw))
	begin, err := decoder.ReadToken()
	if err != nil || begin.Kind() != '{' {
		return false
	}
	for _, field := range strings.Fields(names) {
		name, nullable := strings.CutSuffix(field, "?")
		key, err := decoder.ReadToken()
		if err != nil || key.Kind() != '"' || key.String() != name {
			return false
		}
		value, err := decoder.ReadValue()
		// serde_json represents -0 as floating point, which the integer health fields reject.
		if err != nil || !nullable && value.Kind() == 'n' || bytes.Equal(value, []byte("-0")) {
			return false
		}
	}
	end, err := decoder.ReadToken()
	return err == nil && end.Kind() == '}' && jsonv2.Unmarshal(raw, destination) == nil
}

func decodeHealthDatabase(raw []byte) (storage.Identity, bool) {
	var fields map[string]jsontext.Value
	if jsonv2.Unmarshal(raw, &fields) != nil || len(fields) != 4 {
		return storage.Identity{}, false
	}
	identity, err := storage.DecodeIdentity(string(raw))
	return identity, err == nil
}

func decodeHealthProcess(raw []byte) (host.ProcessIdentity, bool) {
	var wire struct {
		PID           int    `json:"pid"`
		StartIdentity string `json:"start_identity"`
	}
	ok := decodeOrderedHealth(raw, &wire, "pid start_identity")
	return host.ProcessIdentity{PID: wire.PID, StartIdentity: wire.StartIdentity}, ok
}

func decodeHealthObservation(raw []byte) (ObservationHealth, bool) {
	var observation ObservationHealth
	if !decodeOrderedHealth(raw, &observation, "visibility eligibility degraded diagnostic? writer_diagnostic? pending_count gap_count gap_open_since? geometry?") {
		return observation, false
	}
	if observation.Geometry != nil {
		var fields map[string]jsontext.Value
		if jsonv2.Unmarshal(raw, &fields) != nil || !decodeOrderedHealth(fields["geometry"], observation.Geometry, "rows columns min_rows min_columns below_minimum") {
			return observation, false
		}
	}
	switch observation.Visibility {
	case "visible", "obscured", "not_visible", "unknown":
	default:
		return observation, false
	}
	switch observation.Eligibility {
	case "composer_empty", "hold:candidate", "hold:interaction", "hold:unknown", "hold:geometry", "hold:observer_unavailable", "hold:gap":
		return observation, true
	default:
		return observation, false
	}
}

func (snapshot HealthSnapshot) validate(run broker.RunRecord, database storage.Identity) error {
	identity := snapshot.Identity
	if !database.Same(run.DatabaseIdentity) || identity.FleetID != run.FleetID ||
		identity.MemberID != run.MemberID || identity.DirectorMemberID != run.DirectorMemberID ||
		identity.RunID != run.RunID || identity.OwnerEpoch != run.OwnerEpoch || identity.LaunchNonce != run.LaunchNonce {
		return errors.New("control run/database/nonce/epoch identity mismatch")
	}
	if observation := snapshot.Observation; observation != nil {
		if snapshot.Child == nil {
			return errors.New("health observation requires a started child")
		}
		if !observation.valid() {
			return errHealthResponse
		}
	}
	if delivery := snapshot.MessageDelivery; delivery != nil {
		if delivery.MessageID <= 0 {
			return errors.New("health delivery message ID must be positive")
		}
		if snapshot.Child == nil {
			return errors.New("health delivery requires a started child")
		}
	}
	runner := snapshot.Runner
	if int64(runner.PID) != run.OwnerPID || runner.StartIdentity != run.OwnerStartIdentity {
		return errors.New("health runner generation mismatch")
	}
	if err := matchHealthProcess(runner, run.RunnerPID, run.RunnerStartIdentity, "health runner generation mismatch"); err != nil {
		return err
	}
	if snapshot.Child != nil {
		return matchHealthProcess(*snapshot.Child, run.ChildPID, run.ChildStartIdentity, "health child generation mismatch")
	}
	if run.ChildPID != nil {
		return errors.New("health omitted native child identity")
	}
	return nil
}

func matchHealthProcess(process host.ProcessIdentity, pid *int64, generation *string, mismatch string) error {
	if pid == nil || generation == nil || *pid != int64(process.PID) || *generation != process.StartIdentity {
		return errors.New(mismatch)
	}
	matches, err := process.Matches()
	if err != nil {
		return err
	}
	if !matches {
		return errors.New(mismatch)
	}
	return nil
}

func (observation ObservationHealth) valid() bool {
	if observation.PendingCount > 130 || observation.Degraded && observation.Diagnostic == nil {
		return false
	}
	encoded, err := jsonv2.Marshal(observation)
	if err != nil || len(encoded) > 2048 {
		return false
	}
	if writer := observation.WriterDiagnostic; writer != nil && (!observation.Degraded || !validHealthDiagnostic(*writer)) {
		return false
	}
	if gap := observation.GapOpenSince; gap != nil && (!observation.Degraded || observation.Eligibility != "hold:gap" || !validHealthTimestamp(*gap)) {
		return false
	}
	if observation.Diagnostic != nil {
		switch *observation.Diagnostic {
		case "parser_unavailable", "detector_unavailable", "sink_unavailable":
		default:
			return false
		}
	}
	if geometry := observation.Geometry; geometry != nil && geometry.BelowMinimum != (geometry.Rows < geometry.MinRows || geometry.Columns < geometry.MinColumns) {
		return false
	}
	return observation.Eligibility != "composer_empty" || observation.Visibility == "not_visible" && !observation.Degraded && observation.PendingCount == 0
}

func validHealthDiagnostic(text string) bool {
	return len(text) > 0 && len(text) <= 512 && strings.TrimSpace(text) == text &&
		!strings.ContainsFunc(text, func(r rune) bool { return r <= 0x1f || r == 0x7f })
}

func validHealthTimestamp(value string) bool {
	timestamp, err := clock.ParseRFC3339(value)
	if err != nil {
		return false
	}
	_, offset := timestamp.Zone()
	return offset == 0
}
