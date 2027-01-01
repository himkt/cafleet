package broker

import (
	"encoding/json"
	"errors"
	"fmt"

	"github.com/ncruces/go-sqlite3"
)

type RuntimeEventKind string
type NotificationState string
type ArchiveReason string
type InteractionClass string
type InteractionCloseReason string

type RuntimeEventRecord struct {
	EventID, RunID, EventSeq int64
	InteractionID, MessageID *int64
	Kind                     RuntimeEventKind
	ObservedAt               string
	PayloadJSON              json.RawMessage
	NotificationState        NotificationState
	ArchiveReason            *ArchiveReason
}

type InteractionRecord struct {
	InteractionID, RunID, EpisodeSeq int64
	Classification                   InteractionClass
	OpenedAt                         string
	EvidenceJSON                     json.RawMessage
	ClosedAt                         *string
	CloseReason                      *InteractionCloseReason
}

type RuntimeEventView struct {
	Event       RuntimeEventRecord
	Run         RuntimeSnapshot
	Interaction *InteractionRecord
}

func GetEvent(conn *sqlite3.Conn, eventID int64) (_ RuntimeEventView, err error) {
	if !conn.GetAutocommit() {
		return getEventView(conn, eventID)
	}
	tx := conn.Begin()
	defer func() {
		if !conn.GetAutocommit() {
			err = errors.Join(err, databaseError(tx.Rollback()))
		}
	}()
	view, err := getEventView(conn, eventID)
	if err != nil {
		return RuntimeEventView{}, err
	}
	if err := tx.Commit(); err != nil {
		return RuntimeEventView{}, databaseError(err)
	}
	return view, nil
}

func getEventView(conn *sqlite3.Conn, id int64) (RuntimeEventView, error) {
	event, err := readEventRecord(conn, "WHERE e.event_id=?1", id)
	if err != nil {
		return RuntimeEventView{}, err
	}
	if event == nil {
		return RuntimeEventView{}, fmt.Errorf("Event %d not found", id)
	}
	run, err := GetRuntimeSnapshot(conn, event.runID)
	if err != nil {
		return RuntimeEventView{}, err
	}
	if err := event.verify(conn, nil); err != nil {
		return RuntimeEventView{}, err
	}
	return RuntimeEventView{Event: event.publicRecord(), Run: run, Interaction: event.interaction.publicRecord()}, nil
}

func (event *eventRecord) publicRecord() RuntimeEventRecord {
	notification := NotificationState("inbox")
	if event.archiveReason != nil {
		notification = "archived"
	}
	return RuntimeEventRecord{
		EventID: event.id, RunID: event.runID, EventSeq: event.sequence,
		InteractionID: event.interactionID, MessageID: event.messageID, Kind: RuntimeEventKind(event.kind),
		ObservedAt: event.observedAt, PayloadJSON: json.RawMessage(event.payload), NotificationState: notification,
		ArchiveReason: (*ArchiveReason)(event.archiveReason),
	}
}

func (interaction *eventInteraction) publicRecord() *InteractionRecord {
	if interaction == nil {
		return nil
	}
	return &InteractionRecord{
		InteractionID: interaction.id, RunID: interaction.runID, EpisodeSeq: interaction.episode,
		Classification: InteractionClass(interaction.class), OpenedAt: interaction.opened,
		EvidenceJSON: json.RawMessage(interaction.evidence), ClosedAt: interaction.closed,
		CloseReason: (*InteractionCloseReason)(interaction.reason),
	}
}
