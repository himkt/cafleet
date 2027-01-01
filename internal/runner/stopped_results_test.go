//go:build darwin || linux

package runner

import (
	"encoding/json"
	"fmt"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/ncruces/go-sqlite3"
)

func TestStoppedResultsDrainBetweenInteractionCloseAndNativeExit(t *testing.T) {
	f := newStoppedResultsFixture(t)
	seedStoppedResults(t, f.conn, `
		(71,'settled','not_submitted',NULL,'runner_stopped',NULL),
		(72,'uncertain',NULL,'profile',NULL,'short_write'),
		(73,'uncertain',NULL,'profile',NULL,'write_failed'),
		(74,'ready',NULL,NULL,NULL,NULL)`)
	deadline := time.Now().Add(4 * time.Second)
	events := newStoppedResultsServiceEvents(t, f, deadline)
	service := stoppedResultsService(f, events)
	service.input.coordinator.deliveryStage = retainedDeliveryStage{inputID: 72, stage: "partial"}

	tracker := events.controller.tracker
	request := observationTestPermission("open disposable file", "Yes", "No")
	observeEpisode(t, tracker, request, 1, 0)
	opened := observeEpisode(t, tracker, request, 1, 100)
	if len(opened.Transitions) != 1 || opened.Transitions[0].Kind != "interaction_opened" {
		t.Fatalf("fixture did not open an interaction: %+v", opened)
	}
	events.drafts = append(events.drafts, opened.Transitions...)

	finishStoppedResults(t, events, deadline, &lifecycle.ChildExit{Kind: lifecycle.ChildExitCode, Value: 7})
	assertObservationWriteCounts(t, f, 6, 6, 1)
	var lastMessageID int64
	for seq, kind := range []broker.RuntimeEventKind{
		"interaction_opened", "interaction_closed", "input_delivery_result",
		"input_delivery_result", "input_delivery_result", "runner_exited",
	} {
		event := readObservationWriteEvent(t, f, int64(seq+1)).Event
		if event.Kind != kind || *event.MessageID <= lastMessageID {
			t.Fatalf("sequence %d = %s, message ID %d, want %s and ID above %d",
				event.EventSeq, event.Kind, *event.MessageID, kind, lastMessageID)
		}
		lastMessageID = *event.MessageID
	}
	closed := readObservationWriteEvent(t, f, 2)
	if closed.Interaction == nil || closed.Interaction.CloseReason == nil || *closed.Interaction.CloseReason != "process_exited" {
		t.Fatalf("interaction closure = %+v, want process_exited", closed.Interaction)
	}
	assertStoppedResult(t, f, 3, 71, "zero_bytes", "not_submitted", "runner_stopped", "")
	assertStoppedResult(t, f, 4, 72, "partial", "uncertain", "", "short_write")
	assertStoppedResult(t, f, 5, 73, "unknown", "uncertain", "", "write_failed")
	assertObservationWriteCause(t, readObservationWriteEvent(t, f, 6).Event, `{"kind":"native_exit","exit_code":7,"exit_signal":null}`)
}

func TestStoppedResultsRestartFromLastCommittedSequenceAfterRollback(t *testing.T) {
	f := newStoppedResultsFixture(t)
	seedStoppedResults(t, f.conn, `(71,'accepted',NULL,'profile',NULL,NULL)`)
	writer := newObservationTestWriter(t, f)
	controller, err := NewObservationController(stoppedResultsStartingSnapshot(f.run))
	if err != nil {
		t.Fatal(err)
	}
	if err := controller.Started(f.run); err != nil {
		t.Fatal(err)
	}
	events := &serviceEvents{run: f.run, controller: controller, writer: writer, wake: make(chan struct{}, 1)}
	service := stoppedResultsService(f, events)
	deadline := time.Now().Add(4 * time.Second)
	admitStoppedResults(t, service, deadline)
	stepObservationWrite(t, writer, observationWriteRecovered)
	assertStoppedResult(t, f, 1, 71, "submitted", "submitted", "", "")

	seedStoppedResults(t, f.conn, `(72,'settled','not_submitted',NULL,'runner_stopped',NULL)`)
	admitStoppedResults(t, service, deadline)
	commitTried := false
	f.conn.CommitHook(func() bool {
		commitTried = true
		return false
	})
	err = writer.Step(deadline, observationWriteRecovered)
	f.conn.CommitHook(nil)
	if err == nil || !commitTried || !f.conn.GetAutocommit() {
		t.Fatalf("forced event commit failure = %v, commit tried = %t, autocommit = %t",
			err, commitTried, f.conn.GetAutocommit())
	}
	assertObservationWriteCounts(t, f, 1, 1, 0)
	results, err := broker.UnpublishedDeliveryResults(f.reader, f.run.RunID)
	if err != nil || len(results) != 1 || results[0].InputID != 72 {
		t.Fatalf("remaining results after rollback = %+v, %v, want input 72 only", results, err)
	}

	deadline = time.Now().Add(4 * time.Second)
	restarted := newStoppedResultsServiceEvents(t, f, deadline)
	stoppedResultsService(f, restarted)
	finishStoppedResults(t, restarted, deadline, nil)
	assertObservationWriteCounts(t, f, 2, 2, 0)
	assertStoppedResult(t, f, 1, 71, "submitted", "submitted", "", "")
	assertStoppedResult(t, f, 2, 72, "zero_bytes", "not_submitted", "runner_stopped", "")
	if results, err := broker.UnpublishedDeliveryResults(f.reader, f.run.RunID); err != nil || len(results) != 0 {
		t.Fatalf("remaining results after restart = %+v, %v", results, err)
	}
}

func newStoppedResultsFixture(t *testing.T) observationWriteFixture {
	t.Helper()
	f := newObservationWriteFixture(t)
	observationWriteSQL(t, f.conn, fmt.Sprintf(
		`UPDATE member_runs SET child_pid=123,child_start_identity='fixture-child',started_at=%s WHERE run_id=%d`,
		sqlite3.Quote(observationWriteStart), f.run.RunID))
	run, err := broker.GetRun(f.conn, f.run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	f.run = run
	return f
}

func newStoppedResultsServiceEvents(t *testing.T, f observationWriteFixture, deadline time.Time) *serviceEvents {
	t.Helper()
	events, err := newServiceEvents(stoppedResultsStartingSnapshot(f.run), deadline)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := events.Close(); err != nil {
			t.Error(err)
		}
	})
	if err := events.Started(f.run); err != nil {
		t.Fatal(err)
	}
	return events
}

func stoppedResultsStartingSnapshot(run broker.RunRecord) broker.RunRecord {
	run.Status = "starting"
	run.ChildPID, run.ChildStartIdentity, run.StartedAt = nil, nil, nil
	return run
}

func stoppedResultsService(f observationWriteFixture, events *serviceEvents) *memberService {
	service := &memberService{
		conn: f.conn, run: f.run, events: events,
		input: &serviceInput{coordinator: &InputCoordinator{}},
	}
	events.enqueueStoppedResults = service.enqueueStoppedResults
	return service
}

func admitStoppedResults(t *testing.T, service *memberService, deadline time.Time) {
	t.Helper()
	if err := service.enqueueStoppedResults(deadline); err != nil {
		t.Fatal(err)
	}
	if admitted, err := service.events.admitFinalEvents(); err != nil || !admitted {
		t.Fatalf("admit stopped results = %t, %v", admitted, err)
	}
}

func finishStoppedResults(t *testing.T, events *serviceEvents, deadline time.Time, native *lifecycle.ChildExit) {
	t.Helper()
	if unsaved, gap, err := events.FinishEventsUntil(deadline, native); err != nil || unsaved != 0 || gap != 0 {
		t.Fatalf("finish stopped events = %d unsaved, %d gap, %v", unsaved, gap, err)
	}
}

func seedStoppedResults(t *testing.T, conn *sqlite3.Conn, rows string) {
	t.Helper()
	at := sqlite3.Quote(observationWriteStart)
	observationWriteSQL(t, conn, `WITH receipts(id,state,disposition,method,reason,stop) AS (VALUES `+rows+`)
		INSERT INTO member_input_operations(input_id,run_id,operation_key,kind,payload_digest,created_at,updated_at,
			state,disposition,delivery_method,delivery_reason,deferred_at,defer_reason,stop_cause)
		SELECT id,31,'stopped-' || id,'prompt',lower(hex(zeroblob(32))),`+at+`,`+at+`,
			state,disposition,method,reason,`+at+`,'composer_busy',stop FROM receipts`)
}

func assertStoppedResult(t *testing.T, f observationWriteFixture, seq, id int64, stage, status, reason, cause string) {
	t.Helper()
	event := readObservationWriteEvent(t, f, seq).Event
	var payload struct {
		InputID  int64 `json:"input_id"`
		Stage    string
		Delivery struct {
			Status string
			Reason string
		}
		Cause *struct{ Kind string }
	}
	if err := json.Unmarshal(event.PayloadJSON, &payload); err != nil {
		t.Fatal(err)
	}
	if event.Kind != "input_delivery_result" || payload.InputID != id || payload.Stage != stage ||
		payload.Delivery.Status != status || payload.Delivery.Reason != reason ||
		(cause == "" && payload.Cause != nil) || (cause != "" && (payload.Cause == nil || payload.Cause.Kind != cause)) {
		t.Fatalf("sequence %d payload = %s, want input %d, stage %q, status %q, reason %q, cause %q",
			seq, event.PayloadJSON, id, stage, status, reason, cause)
	}
}
