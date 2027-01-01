package broker

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"slices"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestGetEventReturnsInboxViewAndCompleteRunSnapshot(t *testing.T) {
	conn, path := eventFixture(t)
	addEventViewInputs(t, conn)
	canonical := eventAssertBound(t, conn)
	eventExec(t, conn, `UPDATE member_runtime_events SET payload_json=' ' || payload_json WHERE event_id=51;`)
	before := readEventViewDB(t, path)
	wantRun, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}

	view := readEventView(t, conn, 51)
	event := view.Event
	if event.EventID != 51 || event.RunID != 31 || event.EventSeq != 1 || event.Kind != "interaction_opened" ||
		event.ObservedAt != eventTime || !eventViewValue(event.InteractionID, 41) || event.NotificationState != "inbox" ||
		!eventViewValue(event.MessageID, 61) || event.ArchiveReason != nil {
		t.Fatalf("incorrect inbox event: %+v", event)
	}
	assertEventViewJSON(t, event.PayloadJSON, []byte(canonical))
	assertEventViewSnapshot(t, view.Run, wantRun, 41, 71, 73, 75, 77)
	interaction := view.Interaction
	if interaction == nil || interaction.InteractionID != 41 || interaction.RunID != 31 || interaction.EpisodeSeq != 1 ||
		interaction.Classification != "permission_request" || interaction.OpenedAt != eventTime ||
		interaction.ClosedAt != nil || interaction.CloseReason != nil {
		t.Fatalf("incorrect linked interaction: %+v", interaction)
	}
	var payload struct {
		Evidence json.RawMessage `json:"evidence"`
	}
	if err := json.Unmarshal([]byte(canonical), &payload); err != nil {
		t.Fatal(err)
	}
	assertEventViewJSON(t, interaction.EvidenceJSON, payload.Evidence)
	if !conn.GetAutocommit() {
		t.Fatal("standalone event lookup left a read transaction open")
	}
	assertEventViewDBUnchanged(t, path, before)
}

func TestGetEventUsesCallerSnapshotThroughConcurrentCommit(t *testing.T) {
	conn, path := eventFixture(t)
	eventExec(t, conn, `PRAGMA journal_mode=WAL;`)
	addEventViewInputs(t, conn)
	peer := eventOpen(t, path)
	tx := conn.Begin()
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
	wantRun, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	eventExec(t, peer, `BEGIN IMMEDIATE;
		UPDATE member_runs SET status='degraded' WHERE run_id=31;
		UPDATE member_interactions SET closed_at=`+sqlite3.Quote(historyEventTime)+`,close_reason='superseded' WHERE interaction_id=41;
		INSERT INTO member_interactions(interaction_id,run_id,episode_seq,classification,opened_at,evidence_json)
		SELECT 42,31,2,'question',closed_at,evidence_json FROM member_interactions WHERE interaction_id=41;
		UPDATE member_input_operations SET state='settled',disposition='submitted' WHERE input_id=77;
		COMMIT;`)

	nested := readEventView(t, conn, 51)
	assertEventViewSnapshot(t, nested.Run, wantRun, 41, 71, 73, 75, 77)
	if nested.Interaction == nil || nested.Interaction.ClosedAt != nil || nested.Interaction.CloseReason != nil {
		t.Fatalf("nested event lookup observed a later interaction row: %+v", nested.Interaction)
	}
	assertEventViewError(t, conn, 999, "Event 999 not found")
	if conn.GetAutocommit() {
		t.Fatal("nested event lookup ended the caller's transaction")
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}

	wantRun.Status = "degraded"
	standalone := readEventView(t, conn, 51)
	assertEventViewSnapshot(t, standalone.Run, wantRun, 42, 71, 73, 75)
	if standalone.Interaction == nil || standalone.Interaction.InteractionID != 41 ||
		!eventViewValue(standalone.Interaction.ClosedAt, historyEventTime) || !eventViewValue(standalone.Interaction.CloseReason, "superseded") {
		t.Fatalf("historical event must retain its now-closed interaction: %+v", standalone.Interaction)
	}
	if !conn.GetAutocommit() {
		t.Fatal("standalone event lookup left a read transaction open")
	}
}

func TestGetEventReturnsArchivedEventWithoutInboxMessage(t *testing.T) {
	conn, path := eventFixture(t)
	eventExec(t, conn, `UPDATE member_runs SET status='lost' WHERE run_id=31;
		UPDATE members SET status='deregistered' WHERE member_id=12;
		UPDATE fleets SET deleted_at=created_at WHERE fleet_id=1;
		UPDATE member_interactions SET closed_at=`+sqlite3.Quote(historyEventTime)+`,close_reason='monitor_lost' WHERE interaction_id=41;`)
	addHistoryEvent(t, conn, "runner_lost", "NULL", "NULL", "runner_lifecycle", `, 'cause',json('{"kind":"monitor_lost"}')`, "NULL")
	published, err := GetMessage(conn, 62)
	if err != nil {
		t.Fatal(err)
	}
	eventExec(t, conn, `UPDATE member_runtime_events SET message_id=NULL,archive_reason='fleet_deleted' WHERE event_id=52;
		DELETE FROM messages WHERE message_id=62;`)
	before := readEventViewDB(t, path)
	wantRun, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}

	view := readEventView(t, conn, 52)
	event := view.Event
	if event.EventID != 52 || event.RunID != 31 || event.EventSeq != 2 || event.Kind != "runner_lost" ||
		event.ObservedAt != historyEventTime || event.NotificationState != "archived" || event.MessageID != nil ||
		!eventViewValue(event.ArchiveReason, "fleet_deleted") || event.InteractionID != nil || view.Interaction != nil {
		t.Fatalf("incorrect archived event: %+v, interaction=%+v", event, view.Interaction)
	}
	assertEventViewJSON(t, event.PayloadJSON, []byte(published.Text))
	if !reflect.DeepEqual(view.Run.Run, wantRun) || view.Run.CurrentInteractionID != nil || len(view.Run.UnresolvedInputIDs) != 0 {
		t.Fatalf("archived event has incorrect run snapshot: %+v", view.Run)
	}
	if !conn.GetAutocommit() {
		t.Fatal("standalone archived event lookup left a read transaction open")
	}
	assertEventViewDBUnchanged(t, path, before)
}

func TestGetEventRejectsInvalidDurableAssociationsWithoutWrites(t *testing.T) {
	for _, test := range []struct {
		name     string
		id       int64
		mutation string
		err      string
	}{
		{"absent event", 999, "", "Event 999 not found"},
		{"message and archive destination", 51, `PRAGMA ignore_check_constraints=ON;
			UPDATE member_runtime_events SET archive_reason='member_inactive' WHERE event_id=51;
			PRAGMA ignore_check_constraints=OFF;`,
			"invalid stored value for member_runtime_events.message_id/archive_reason: exactly one notification destination is required"},
		{"neither notification destination", 51, `PRAGMA ignore_check_constraints=ON;
			UPDATE member_runtime_events SET message_id=NULL WHERE event_id=51;
			PRAGMA ignore_check_constraints=OFF;`,
			"invalid stored value for member_runtime_events.message_id/archive_reason: exactly one notification destination is required"},
		{"missing linked message", 51, `PRAGMA foreign_keys=OFF;
			DELETE FROM messages WHERE message_id=61;
			PRAGMA foreign_keys=ON;`,
			"Message 61 not found"},
		{"altered inbox text", 51, `UPDATE messages SET text=' ' || text WHERE message_id=61;`,
			"invalid stored value for message_id: event/message association mismatch"},
		{"interaction moved to another run", 51, `UPDATE member_interactions SET run_id=32 WHERE interaction_id=41;`,
			"invalid stored value for member_runtime_events.interaction_id: cross-run interaction"},
		{"archived event payload conflicts with durable fields", 51, `UPDATE member_runtime_events
			SET message_id=NULL,archive_reason='member_inactive',payload_json=json_set(payload_json,'$.event_seq',2) WHERE event_id=51;`,
			"invalid stored value for payload_json: stored payload does not match its event"},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, path := eventFixture(t)
			if test.mutation != "" {
				eventExec(t, conn, test.mutation)
			}
			before := readEventViewDB(t, path)
			assertEventViewError(t, conn, test.id, test.err)
			if !conn.GetAutocommit() {
				t.Fatal("failed standalone event lookup left a read transaction open")
			}
			assertEventViewDBUnchanged(t, path, before)
		})
	}
}

func addEventViewInputs(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	eventExec(t, conn, fmt.Sprintf(`
		INSERT INTO member_input_operations(input_id,run_id,operation_key,kind,payload_digest,state,
			created_at,updated_at,disposition,deferred_at,defer_reason,delivery_method)
		SELECT input_id,run_id,'view-fixture-' || input_id,'prompt',lower(hex(zeroblob(32))),state,
			%[1]s,%[1]s,disposition,deferred_at,defer_reason,CASE WHEN state <> 'ready' THEN 'profile' END
		FROM (SELECT 77 input_id,31 run_id,'uncertain' state,NULL disposition,NULL deferred_at,NULL defer_reason
			UNION ALL SELECT 75,31,'ready',NULL,%[1]s,'composer_busy'
			UNION ALL SELECT 73,31,'accepted',NULL,NULL,NULL
			UNION ALL SELECT 71,31,'in_progress',NULL,NULL,NULL
			UNION ALL SELECT 70,31,'ready',NULL,NULL,NULL
			UNION ALL SELECT 72,31,'settled','submitted',NULL,NULL
			UNION ALL SELECT 74,32,'uncertain',NULL,NULL,NULL);`, sqlite3.Quote(eventTime)))
}

func assertEventViewSnapshot(t *testing.T, got RuntimeSnapshot, wantRun RunRecord, current int64, inputs ...int64) {
	t.Helper()
	if !reflect.DeepEqual(got.Run, wantRun) || !eventViewValue(got.CurrentInteractionID, current) || !slices.Equal(got.UnresolvedInputIDs, inputs) {
		t.Fatalf("event snapshot = %+v; want run %+v, interaction %d, and unresolved inputs %v", got, wantRun, current, inputs)
	}
}

func readEventView(t *testing.T, conn *sqlite3.Conn, id int64) RuntimeEventView {
	t.Helper()
	got, err := GetEvent(conn, id)
	if err != nil {
		t.Fatalf("read event %d: %v", id, err)
	}
	return got
}

func assertEventViewError(t *testing.T, conn *sqlite3.Conn, id int64, want string) {
	t.Helper()
	got, err := GetEvent(conn, id)
	if err == nil || err.Error() != want || !reflect.DeepEqual(got, RuntimeEventView{}) {
		t.Fatalf("read event %d = %+v, %v; want an empty view and %q", id, got, err, want)
	}
}

func assertEventViewJSON(t *testing.T, gotBytes, wantBytes []byte) {
	t.Helper()
	var got, want any
	if err := json.Unmarshal(gotBytes, &got); err != nil {
		t.Fatalf("decode returned JSON: %v", err)
	}
	if err := json.Unmarshal(wantBytes, &want); err != nil {
		t.Fatalf("decode fixture JSON: %v", err)
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("stored JSON = %s; want %s", gotBytes, wantBytes)
	}
}

func readEventViewDB(t *testing.T, path string) []byte {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func assertEventViewDBUnchanged(t *testing.T, path string, before []byte) {
	t.Helper()
	if !bytes.Equal(readEventViewDB(t, path), before) {
		t.Fatal("event lookup changed the durable database")
	}
}

func eventViewValue[T comparable](value *T, want T) bool {
	return value != nil && *value == want
}
