package broker

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"math"
	"time"

	"github.com/ncruces/go-sqlite3"
)

type PersistenceMode string

const (
	PersistenceLive     PersistenceMode = "live"
	PersistenceRecovery PersistenceMode = "recovery"
)

func PersistTransition(conn *sqlite3.Conn, owner RunOwner, transition ObservedTransition, mode PersistenceMode) (RuntimeEventRecord, bool, error) {
	var event RuntimeEventRecord
	var inserted bool
	err := ownedTransaction(conn, owner, func(run RunRecord) (err error) {
		event, inserted, err = persistVerifiedTransition(conn, run, transition, mode)
		return err
	})
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	return event, inserted, nil
}

func PersistTransitionInTransaction(conn *sqlite3.Conn, run RunRecord, transition ObservedTransition, mode PersistenceMode) (RuntimeEventRecord, bool, error) {
	if conn.GetAutocommit() {
		return RuntimeEventRecord{}, false, errors.New("event persistence requires a caller-owned transaction")
	}
	current, err := ValidateOwner(conn, run.Owner())
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	return persistVerifiedTransition(conn, current, transition, mode)
}

func persistVerifiedTransition(conn *sqlite3.Conn, run RunRecord, transition ObservedTransition, mode PersistenceMode) (RuntimeEventRecord, bool, error) {
	if err := ValidateTransition(run, transition); err != nil {
		return RuntimeEventRecord{}, false, err
	}
	switch mode {
	case PersistenceLive:
	case PersistenceRecovery:
		if run.OwnerKind != "reconciler" {
			return RuntimeEventRecord{}, false, eventInvalid("owner_kind", "recovery requires reconciler ownership")
		}
	default:
		return RuntimeEventRecord{}, false, eventInvalid("persistence_mode", string(mode))
	}
	retry, err := eventForRetry(conn, transition)
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	if retry != nil {
		return *retry, false, nil
	}
	if mode == PersistenceLive {
		switch run.Status {
		case "exited", "failed", "lost":
			return RuntimeEventRecord{}, false, eventInvalid("member_runs.status", "terminal runs accept only committed retries or owned recovery")
		}
		if transition.Kind == "runner_lost" {
			return RuntimeEventRecord{}, false, eventInvalid("kind", "observer loss requires explicit recovery ownership")
		}
	}
	archive, err := eventOwnershipArchive(conn, run)
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	if mode == PersistenceLive && (archive != nil || run.OwnerKind != "runner") {
		return RuntimeEventRecord{}, false, eventInvalid("notification_state", "live notification requires active runner ownership")
	}
	record := eventRecord{runID: run.RunID, sequence: transition.EventSeq, memberID: run.MemberID,
		fleetID: run.FleetID, directorID: run.DirectorMemberID, kind: string(transition.Kind), observedAt: transition.ObservedAt}
	payload := eventPayload{
		RunID: record.runID, Sequence: record.sequence, MemberID: record.memberID, FleetID: record.fleetID,
		DirectorID: record.directorID, Kind: record.kind, ObservedAt: record.observedAt,
		Classification: (*string)(transition.Classification), CloseReason: (*string)(transition.CloseReason),
		Source: "runner_lifecycle", Evidence: jsontext.Value(transition.EvidenceJSON),
	}
	switch transition.Kind {
	case "interaction_opened", "interaction_closed":
		payload.Source = "runner_screen"
	case "input_delivery_result", "input_delivery_stalled":
		reason, err := projectDeliveryWrite(conn, run, transition, &payload)
		if err != nil {
			return RuntimeEventRecord{}, false, err
		}
		if archive == nil {
			archive = reason
		}
	default:
		payload.Cause = jsontext.Value(transition.CauseJSON)
	}
	latest, err := LatestEventSeq(conn, run.RunID)
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	next := int64(1)
	if latest != nil {
		if *latest == math.MaxInt64 {
			return RuntimeEventRecord{}, false, eventInvalid("event_seq", "event sequence is not the run's next value")
		}
		next = *latest + 1
	}
	if transition.EventSeq != next {
		return RuntimeEventRecord{}, false, eventInvalid("event_seq", "event sequence is not the run's next value")
	}
	return insertEventTransition(conn, run, transition, record, payload, archive)
}

func eventForRetry(conn *sqlite3.Conn, transition ObservedTransition) (*RuntimeEventRecord, error) {
	id, err := eventWriteID(conn, `SELECT event_id FROM member_runtime_events WHERE run_id=?1 AND event_seq=?2`,
		transition.RunID, transition.EventSeq)
	if err != nil || id == nil {
		return nil, err
	}
	view, err := GetEvent(conn, *id)
	if err != nil {
		return nil, err
	}
	original, err := OriginalTransition(view)
	if err != nil {
		return nil, err
	}
	if !sameTransition(original, transition) {
		return nil, eventInvalid("event_seq", "conflicting original transition")
	}
	return &view.Event, nil
}

func sameTransition(a, b ObservedTransition) bool {
	return a.RunID == b.RunID && a.EventSeq == b.EventSeq && a.Kind == b.Kind && a.ObservedAt == b.ObservedAt &&
		sameTransitionOptional(a.EpisodeSeq, b.EpisodeSeq) && sameTransitionOptional(a.Classification, b.Classification) &&
		sameTransitionOptional(a.CloseReason, b.CloseReason) &&
		sameEventJSON(jsontext.Value(a.EvidenceJSON), jsontext.Value(b.EvidenceJSON)) &&
		(len(a.CauseJSON) == 0 && len(b.CauseJSON) == 0 || sameEventJSON(jsontext.Value(a.CauseJSON), jsontext.Value(b.CauseJSON)))
}

func sameTransitionOptional[T comparable](a, b *T) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}

func eventOwnershipArchive(conn *sqlite3.Conn, run RunRecord) (*ArchiveReason, error) {
	fleet, err := RequireFleet(conn, run.FleetID)
	if err != nil {
		return nil, err
	}
	_, memberActive, err := messageMemberFleet(conn, run.MemberID)
	if err != nil {
		return nil, err
	}
	_, directorActive, err := messageMemberFleet(conn, run.DirectorMemberID)
	if err != nil {
		return nil, err
	}
	var reason ArchiveReason
	switch {
	case fleet.DeletedAt != nil:
		reason = "fleet_deleted"
	case !memberActive:
		reason = "member_inactive"
	case !directorActive:
		reason = "director_inactive"
	default:
		return nil, nil
	}
	return &reason, nil
}

func insertEventTransition(conn *sqlite3.Conn, run RunRecord, transition ObservedTransition,
	record eventRecord, payload eventPayload, archive *ArchiveReason,
) (event RuntimeEventRecord, inserted bool, err error) {
	defer func() {
		if err != nil {
			event, inserted = RuntimeEventRecord{}, false
		}
	}()
	savepoint := conn.Savepoint()
	defer savepoint.Release(&err)
	interactionID, err := applyEventInteraction(conn, transition)
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	record.interactionID = interactionID
	if archive == nil {
		messageID, err := queueEventMessage(conn, run)
		if err != nil {
			return RuntimeEventRecord{}, false, err
		}
		record.messageID = &messageID
	}
	if err := execEventRow(conn, `INSERT INTO member_runtime_events
		(run_id,event_seq,interaction_id,kind,observed_at,payload_json,message_id,archive_reason)
		VALUES (?1,?2,?3,?4,?5,'{}',?6,?7)`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, record.runID), stmt.BindInt64(2, record.sequence),
			bindEventID(stmt, 3, interactionID), stmt.BindText(4, record.kind), stmt.BindText(5, record.observedAt),
			bindEventID(stmt, 6, record.messageID), bindRegistrationText(stmt, 7, (*string)(archive)))
	}); err != nil {
		return RuntimeEventRecord{}, false, err
	}
	record.id = conn.LastInsertRowID()
	payload.ID, payload.InteractionID = record.id, interactionID
	payload.Action = record.action(&payload, run.DatabaseIdentity.CanonicalPath())
	raw, err := json.Marshal(payload)
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	if len(raw) > eventPayloadLimit {
		return RuntimeEventRecord{}, false, eventInvalid("payload_json", "complete payload exceeds bound")
	}
	if err := publishEventPayload(conn, record, string(raw)); err != nil {
		return RuntimeEventRecord{}, false, err
	}
	if transition.Kind == "runner_exited" {
		if err := settleEventExit(conn, transition); err != nil {
			return RuntimeEventRecord{}, false, err
		}
	}
	view, err := GetEvent(conn, record.id)
	if err != nil {
		return RuntimeEventRecord{}, false, err
	}
	return view.Event, true, nil
}

func queueEventMessage(conn *sqlite3.Conn, run RunRecord) (int64, error) {
	now := time.Now().UTC().Format("2006-01-02T15:04:05.000000+00:00")
	if err := execEventRow(conn, `INSERT INTO messages
		(from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
		VALUES (?1,?2,?3,'queued',?3,'{}')`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, run.MemberID), stmt.BindInt64(2, run.DirectorMemberID), stmt.BindText(3, now))
	}); err != nil {
		return 0, err
	}
	return conn.LastInsertRowID(), nil
}

func publishEventPayload(conn *sqlite3.Conn, record eventRecord, payload string) error {
	if err := execEventRow(conn, `UPDATE member_runtime_events SET payload_json=?1 WHERE event_id=?2`,
		func(stmt *sqlite3.Stmt) error {
			return errors.Join(stmt.BindText(1, payload), stmt.BindInt64(2, record.id))
		}); err != nil {
		return err
	}
	if record.messageID == nil {
		return nil
	}
	return execEventRow(conn, `UPDATE messages SET text=?1 WHERE message_id=?2`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindText(1, payload), stmt.BindInt64(2, *record.messageID))
	})
}

func applyEventInteraction(conn *sqlite3.Conn, transition ObservedTransition) (*int64, error) {
	if transition.EpisodeSeq == nil {
		return nil, nil
	}
	if transition.Kind != "interaction_opened" {
		return closeEventInteraction(conn, transition)
	}
	latest, err := eventWriteID(conn, `SELECT MAX(episode_seq) FROM member_interactions WHERE run_id=?1`, transition.RunID)
	if err != nil {
		return nil, err
	}
	episode := *transition.EpisodeSeq
	if latest != nil && episode <= *latest {
		return nil, eventInvalid("episode_seq", "episode sequence is not increasing")
	}
	evidence, err := json.Marshal(jsontext.Value(transition.EvidenceJSON))
	if err != nil {
		return nil, err
	}
	if err := execEventRow(conn, `INSERT INTO member_interactions(run_id,episode_seq,classification,opened_at,evidence_json)
		VALUES (?1,?2,?3,?4,?5)`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, transition.RunID), stmt.BindInt64(2, episode),
			stmt.BindText(3, string(*transition.Classification)), stmt.BindText(4, transition.ObservedAt), stmt.BindText(5, string(evidence)))
	}); err != nil {
		return nil, err
	}
	id := conn.LastInsertRowID()
	return &id, nil
}

func closeEventInteraction(conn *sqlite3.Conn, transition ObservedTransition) (*int64, error) {
	id, err := openEventInteractionID(conn, transition)
	if err != nil {
		return nil, err
	}
	if err := execEventRow(conn, `UPDATE member_interactions SET closed_at=?1,close_reason=?2 WHERE interaction_id=?3`,
		func(stmt *sqlite3.Stmt) error {
			return errors.Join(stmt.BindText(1, transition.ObservedAt),
				stmt.BindText(2, string(*transition.CloseReason)), stmt.BindInt64(3, id))
		}); err != nil {
		return nil, err
	}
	return &id, nil
}

func openEventInteractionID(conn *sqlite3.Conn, transition ObservedTransition) (_ int64, err error) {
	stmt, _, err := conn.Prepare(`SELECT interaction_id,classification,closed_at,evidence_json
		FROM member_interactions WHERE run_id=?1 AND episode_seq=?2`)
	if err != nil {
		return 0, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := errors.Join(stmt.BindInt64(1, transition.RunID), stmt.BindInt64(2, *transition.EpisodeSeq)); err != nil {
		return 0, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return 0, databaseError(err)
		}
		return 0, errors.New("database error: Query returned no rows")
	}
	columns := eventColumns{stmt: stmt}
	id, class, closed, evidence := columns.integer(), columns.text(), columns.optionalText(), columns.text()
	if columns.err != nil {
		return 0, columns.err
	}
	if err := validateEventEvidence(jsontext.Value(evidence), nil); err != nil {
		return 0, err
	}
	if closed != nil || class != string(*transition.Classification) {
		return 0, eventInvalid("interaction_id", "episode is closed or classification changed")
	}
	return id, nil
}

func settleEventExit(conn *sqlite3.Conn, transition ObservedTransition) error {
	cause, err := eventObject(jsontext.Value(transition.CauseJSON), "cause_json")
	if err != nil {
		return err
	}
	var code *int64
	if value, ok := cause["exit_code"]; ok && value.Kind() != 'n' {
		exit, err := eventValue[int64](value, "exit_code")
		if err != nil {
			return err
		}
		code = &exit
	}
	return execEventRow(conn, `UPDATE member_runs SET status='exited',ended_at=?1,exit_code=?2 WHERE run_id=?3`,
		func(stmt *sqlite3.Stmt) error {
			return errors.Join(stmt.BindText(1, transition.ObservedAt), bindEventID(stmt, 2, code),
				stmt.BindInt64(3, transition.RunID))
		})
}

func eventWriteID(conn *sqlite3.Conn, query string, ids ...int64) (_ *int64, err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	for index, id := range ids {
		if err := stmt.BindInt64(index+1, id); err != nil {
			return nil, databaseError(err)
		}
	}
	if !stmt.Step() {
		return nil, databaseError(stmt.Err())
	}
	columns := eventColumns{stmt: stmt}
	id := columns.optionalInteger()
	return id, columns.err
}

func execEventRow(conn *sqlite3.Conn, query string, bind func(*sqlite3.Stmt) error) error {
	if err := execStatement(conn, query, bind); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return errors.New("event persistence requires exactly one changed row")
	}
	return nil
}

func bindEventID(stmt *sqlite3.Stmt, index int, value *int64) error {
	if value == nil {
		return stmt.BindNull(index)
	}
	return stmt.BindInt64(index, *value)
}
