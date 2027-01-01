package broker

import (
	"bytes"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"slices"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const eventPayloadLimit = 16 * 1024

type eventRecord struct {
	id, runID, sequence, memberID, fleetID, directorID int64
	interactionID, messageID                           *int64
	kind, observedAt, payload                          string
	archiveReason                                      *string
	backend, identity, instance                        string
	interaction                                        *eventInteraction
}

type eventInteraction struct {
	id, runID, episode int64
	class, opened      string
	evidence           string
	closed, reason     *string
}

func VerifiedMessageEventID(conn *sqlite3.Conn, message Message) (*int64, error) {
	if conn.GetAutocommit() {
		return nil, errors.New("event association verification requires a read transaction")
	}
	event, err := readEventRecord(conn, "WHERE e.message_id=?1", message.MessageID)
	if err != nil || event == nil {
		return nil, err
	}
	if err := event.verify(conn, &message); err != nil {
		return nil, err
	}
	return &event.id, nil
}

func (event *eventRecord) verify(conn *sqlite3.Conn, selected *Message) error {
	identity, err := storage.DecodeIdentity(event.identity)
	if err != nil {
		return eventInvalid("member_runs.database_identity_json", err.Error())
	}
	fields, err := eventObject(jsontext.Value(event.identity), "member_runs.database_identity_json")
	if err != nil {
		return err
	}
	if identity.InstanceID != event.instance || len(fields) != 4 {
		return eventInvalid("member_runs.database_identity_json", "event run belongs to a different database")
	}
	if err := identity.CheckFile(conn); err != nil {
		return eventInvalid("member_runs.database_identity_json", "event run belongs to a different database")
	}
	payload, err := event.verifyPayload(conn, identity.CanonicalPath())
	if err != nil {
		return err
	}
	if len(payload) > eventPayloadLimit {
		return eventInvalid("payload_json", "payload exceeds bound")
	}
	if event.messageID == nil {
		if selected != nil {
			return eventInvalid("message_id", "only inbox events bind a message")
		}
		return nil
	}
	if min(event.id, event.runID, event.memberID, event.fleetID, event.directorID) <= 0 {
		return eventInvalid("event_id", "runtime event association requires positive identifiers")
	}
	if selected == nil {
		message, err := GetMessage(conn, *event.messageID)
		if err != nil {
			return err
		}
		selected = &message
	}
	if selected.MessageID != *event.messageID || selected.FromMemberID != event.memberID ||
		selected.ToMemberID != event.directorID || selected.Text != string(payload) {
		return eventInvalid("message_id", "event/message association mismatch")
	}
	return nil
}

func readEventRecord(conn *sqlite3.Conn, selector string, id int64) (_ *eventRecord, err error) {
	const query = `SELECT e.event_id, e.run_id, e.event_seq, e.interaction_id,
		e.kind, e.observed_at, e.payload_json, e.message_id, e.archive_reason,
		r.member_id, r.fleet_id, r.director_member_id, r.backend, r.database_identity_json,
		db.instance_id, m.fleet_id, d.fleet_id, f.director_member_id, m.status, d.status,
		i.interaction_id, i.run_id, i.episode_seq, i.classification,
		i.opened_at, i.evidence_json, i.closed_at, i.close_reason
		FROM member_runtime_events AS e
		LEFT JOIN member_runs AS r ON r.run_id=e.run_id
		LEFT JOIN members AS m ON m.member_id=r.member_id
		LEFT JOIN members AS d ON d.member_id=r.director_member_id
		LEFT JOIN fleets AS f ON f.fleet_id=r.fleet_id
		LEFT JOIN member_interactions AS i ON i.interaction_id=e.interaction_id
		LEFT JOIN runtime_database_identity AS db ON db.singleton_id=1
		`
	stmt, _, err := conn.Prepare(query + selector)
	if err != nil {
		return nil, databaseError(err)
	}
	defer func() { err = errors.Join(err, databaseError(stmt.Close())) }()
	if err := stmt.BindInt64(1, id); err != nil {
		return nil, databaseError(err)
	}
	if !stmt.Step() {
		return nil, databaseError(stmt.Err())
	}

	c := eventColumns{stmt: stmt}
	event := &eventRecord{id: c.integer(), runID: c.integer(), sequence: c.integer(),
		interactionID: c.optionalInteger(), kind: c.text(), observedAt: c.text(), payload: c.text(),
		messageID: c.optionalInteger(), archiveReason: c.optionalText()}
	if c.err != nil {
		return nil, c.err
	}
	if (event.messageID == nil) == (event.archiveReason == nil) {
		return nil, eventInvalid("member_runtime_events.message_id/archive_reason", "exactly one notification destination is required")
	}
	if reason := event.archiveReason; reason != nil &&
		!slices.Contains([]string{"member_inactive", "fleet_deleted", "director_inactive", "head_not_ready", "duplicate_delivery"}, *reason) {
		return nil, eventInvalid("member_runtime_events.archive_reason", *reason)
	}

	if stmt.ColumnType(c.index) == sqlite3.NULL {
		return nil, fmt.Errorf("Run %d not found", event.runID)
	}
	event.memberID, event.fleetID, event.directorID = c.integer(), c.integer(), c.integer()
	event.backend, event.identity, event.instance = c.text(), c.text(), c.text()
	memberFleet, directorFleet, fleetDirector := c.integer(), c.integer(), c.integer()
	c.memberStatus()
	c.memberStatus()
	if c.err != nil {
		return nil, c.err
	}
	if memberFleet != event.fleetID || directorFleet != event.fleetID ||
		fleetDirector != event.directorID || event.memberID == event.directorID {
		return nil, eventInvalid("member_runs.ownership", "member/fleet/Director mismatch")
	}
	if event.interactionID != nil {
		i := &eventInteraction{id: c.integer(), runID: c.integer(), episode: c.integer(),
			class: c.text(), opened: c.text(), evidence: c.text(), closed: c.optionalText(), reason: c.optionalText()}
		if c.err != nil {
			return nil, c.err
		}
		if i.id <= 0 {
			return nil, eventInvalid("interaction_id", "positive interaction identity required")
		}
		if i.runID != event.runID {
			return nil, eventInvalid("member_runtime_events.interaction_id", "cross-run interaction")
		}
		if !slices.Contains([]string{"permission_request", "question", "unknown_interaction"}, i.class) {
			return nil, eventInvalid("member_interactions.classification", i.class)
		}
		if i.reason != nil && !slices.Contains([]string{"not_visible", "superseded", "process_exited", "monitor_lost"}, *i.reason) {
			return nil, eventInvalid("member_interactions.close_reason", *i.reason)
		}
		event.interaction = i
	}
	return event, nil
}

type eventColumns struct {
	stmt  *sqlite3.Stmt
	index int
	err   error
}

func (c *eventColumns) text() string {
	return eventColumn(c, readText)
}

func (c *eventColumns) integer() int64 {
	return eventColumn(c, readInt64)
}

func (c *eventColumns) optionalText() *string {
	return eventOptionalColumn(c, readText)
}

func (c *eventColumns) optionalInteger() *int64 {
	return eventOptionalColumn(c, readInt64)
}

func (c *eventColumns) memberStatus() {
	eventColumn(c, readMemberActive)
}

func eventColumn[T any](c *eventColumns, read func(*sqlite3.Stmt, int) (T, error)) (value T) {
	if c.err == nil {
		value, c.err = read(c.stmt, c.index)
	}
	c.index++
	return value
}

func eventOptionalColumn[T any](c *eventColumns, read func(*sqlite3.Stmt, int) (T, error)) *T {
	if c.stmt.ColumnType(c.index) == sqlite3.NULL {
		c.index++
		return nil
	}
	value := eventColumn(c, read)
	return &value
}

func eventInvalid(field, reason string) error {
	return fmt.Errorf("invalid stored value for %s: %s", field, reason)
}

func eventObject(raw jsontext.Value, field string) (map[string]jsontext.Value, error) {
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(raw, &fields); err != nil || fields == nil {
		return nil, eventInvalid(field, "object required")
	}
	return fields, nil
}

func eventValue[T any](raw jsontext.Value, field string) (T, error) {
	var value *T
	if err := json.Unmarshal(raw, &value); err != nil || value == nil {
		var zero T
		return zero, eventInvalid(field, "required value has the wrong type or is missing")
	}
	return *value, nil
}

func sameEventJSON(a, b jsontext.Value) bool {
	a, b = slices.Clone(a), slices.Clone(b)
	return a.Format(jsontext.ReorderRawObjects(true)) == nil &&
		b.Format(jsontext.ReorderRawObjects(true)) == nil && bytes.Equal(a, b)
}
