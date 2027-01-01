package broker

import (
	"encoding/json"
	"fmt"
	"reflect"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestPersistDeliveryStallArchivesDuplicateBeforeHeadNotReady(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	seedDeliveryWriteReceipts(t, conn, `(71,31,'ready',NULL,NULL,NULL,NULL,1,NULL),
		(72,31,'ready',NULL,NULL,NULL,NULL,1,NULL)`)
	head := deliveryWriteStall(run, 1, "71", "null", eventTime)
	first := mustPersistEventWrite(t, conn, run.Owner(), head, PersistenceLive)
	reader := eventOpen(t, path)
	assertEventWriteInbox(t, reader, run, first, string(first.PayloadJSON))
	assertDeliveryWriteFields(t, first, map[string]string{
		"input_id": "71", "blocked_by_input_id": "null", "waiting_since": fmt.Sprintf("%q", eventTime),
	})
	assertDeliveryWriteAction(t, first, "review_stalled_delivery", []string{"cafleet", "member", "capture", "12", "--json", "--database-url", "sqlite:///" + path})

	eventExec(t, conn, `UPDATE member_input_operations SET state='settled',disposition='not_submitted',
		delivery_reason='target_inactive' WHERE input_id IN (71,72);`)
	assertDeliveryWriteArchive(t, conn, run, deliveryWriteStall(run, 2, "71", "null", historyEventTime), "duplicate_delivery")
	assertDeliveryWriteArchive(t, conn, run, deliveryWriteStall(run, 3, "72", "null", historyEventTime), "head_not_ready")
	assertEventWriteRetry(t, conn, run.Owner(), head, PersistenceLive, first)
	assertEventWriteCounts(t, reader, 3, 1, 0)
}

func TestPersistDeliveryStallRejectsForeignBlockerAndPublishesSettledLocalBlocker(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	seedDeliveryWriteReceipts(t, conn, `(71,32,'in_progress',NULL,NULL,'profile',NULL,0,NULL),
		(72,31,'settled','submitted','audit:pane','profile',NULL,0,'write_failed')`)
	before := readEventViewDB(t, path)
	_, inserted, err := PersistTransition(conn, run.Owner(), deliveryWriteStall(run, 1, "null", "71", eventTime), PersistenceLive)
	messageTestError(t, err, "invalid stored value for blocked_by_input_id: a stalled blocker is an input of this run")
	if inserted {
		t.Fatal("foreign blocker consumed its event sequence")
	}
	assertEventViewDBUnchanged(t, path, before)

	first := mustPersistEventWrite(t, conn, run.Owner(), deliveryWriteStall(run, 1, "null", "72", eventTime), PersistenceLive)
	assertEventWriteInbox(t, conn, run, first, string(first.PayloadJSON))
	assertDeliveryWriteFields(t, first, map[string]string{
		"input_id": "null", "blocked_by_input_id": "72", "waiting_since": fmt.Sprintf("%q", eventTime),
	})
	assertDeliveryWriteAction(t, first, "reconcile_uncertain_input", []string{"cafleet", "input", "show", "72", "--json", "--database-url", "sqlite:///" + path})
	assertEventWriteCounts(t, conn, 1, 1, 0)
}

func TestPersistSubmittedDeliveryChecksStageAndUnlocksAuditedSettlement(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	seedDeliveryWriteReceipts(t, conn, `(76,31,'uncertain',NULL,NULL,'profile',NULL,0,'write_failed'),
		(71,31,'accepted',NULL,NULL,'profile',NULL,1,NULL),
		(72,31,'accepted',NULL,NULL,'profile',NULL,0,NULL),
		(73,31,'ready',NULL,NULL,NULL,NULL,1,NULL),
		(74,31,'settled','not_submitted',NULL,NULL,'target_inactive',1,NULL),
		(75,31,'settled','not_submitted','audit:cancelled',NULL,NULL,1,NULL),
		(77,32,'accepted',NULL,NULL,'profile',NULL,1,NULL)`)
	reader := eventOpen(t, path)
	accepted := readInputReceipt(t, reader, 71)
	if committed, err := SubmittedResultCommitted(reader, accepted); err != nil || committed {
		t.Fatalf("unpublished submitted receipt reported committed = (%t, %v)", committed, err)
	}
	other := []UnpublishedDeliveryResult{{InputID: 74, Stage: "zero_bytes"}, {InputID: 76, Stage: "unknown", Cause: inputReadPtr(StopCause("write_failed"))}}
	assertUnpublishedDeliveryWrite(t, reader, run, append([]UnpublishedDeliveryResult{{InputID: 71, Stage: "submitted"}}, other...)...)
	before := readEventViewDB(t, path)
	_, _, err := PersistTransition(conn, run.Owner(), deliveryWriteResult(run, 1, 71, "partial", ""), PersistenceLive)
	messageTestError(t, err, "invalid stored value for cause_json.stage: delivery result stage does not match the first result")
	_, _, err = PersistTransition(conn, run.Owner(), deliveryWriteResult(run, 1, 71, "submitted", "short_write"), PersistenceLive)
	messageTestError(t, err, "invalid stored value for cause_json.cause: delivery result cause does not match the first result")
	assertEventViewDBUnchanged(t, path, before)
	assertEventWriteCounts(t, reader, 0, 0, 0)

	result := deliveryWriteResult(run, 1, 71, "submitted", "")
	first := mustPersistEventWrite(t, conn, run.Owner(), result, PersistenceLive)
	assertEventWriteInbox(t, reader, run, first, string(first.PayloadJSON))
	assertDeliveryWriteFields(t, first, map[string]string{
		"input_id": "71", "delivery": `{"status":"submitted","method":"profile","reason":null}`,
		"stage": `"submitted"`, "cause": "", "director_action": "null",
	})
	assertUnpublishedDeliveryWrite(t, reader, run, other...)
	if committed, err := SubmittedResultCommitted(reader, accepted); err != nil || !committed {
		t.Fatalf("published submitted receipt committed = (%t, %v)", committed, err)
	}

	tx, err := conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	}()
	settled, err := SettleOwnedInputInTransaction(conn, run.Owner(), accepted, "not_submitted", "audit:pane")
	if err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	assertInputDeliveryJSON(t, settled, `{"status":"not_submitted","method":"profile","reason":null}`)
	assertEventWriteRetry(t, conn, run.Owner(), result, PersistenceLive, first)
	assertEventWriteInbox(t, reader, run, first, string(first.PayloadJSON))
	assertUnpublishedDeliveryWrite(t, reader, run, other...)
}

func TestPersistStoppedDeliveryPreservesFirstUncertaintyAcrossSettlement(t *testing.T) {
	for _, settleFirst := range []bool{false, true} {
		name := "published before settlement"
		if settleFirst {
			name = "published after settlement"
		}
		t.Run(name, func(t *testing.T) {
			conn, path, run := eventWriteFixture(t)
			seedDeliveryWriteReceipts(t, conn, `(71,31,'uncertain',NULL,NULL,'profile',NULL,1,'short_write')`)
			reader := eventOpen(t, path)
			settle := func() {
				t.Helper()
				eventExec(t, conn, `UPDATE member_input_operations SET state='settled',disposition='submitted',
					evidence_ref='audit:pane' WHERE input_id=71;`)
			}
			if settleFirst {
				settle()
			}
			assertUnpublishedDeliveryWrite(t, reader, run, UnpublishedDeliveryResult{InputID: 71, Stage: "unknown", Cause: inputReadPtr(StopCause("short_write"))})
			result := deliveryWriteResult(run, 1, 71, "partial", "short_write")
			first := mustPersistEventWrite(t, conn, run.Owner(), result, PersistenceLive)
			if !settleFirst {
				settle()
			}
			assertEventWriteInbox(t, reader, run, first, string(first.PayloadJSON))
			assertDeliveryWriteFields(t, first, map[string]string{
				"input_id": "71", "delivery": `{"status":"uncertain","method":"profile","reason":null}`,
				"stage": `"partial"`, "cause": `{"kind":"short_write"}`, "director_action": "null",
			})
			assertUnpublishedDeliveryWrite(t, reader, run)
			result.EventSeq = 2
			archived := assertDeliveryWriteArchive(t, conn, run, result, "duplicate_delivery")
			assertDeliveryWriteFields(t, archived, map[string]string{
				"delivery": `{"status":"uncertain","method":"profile","reason":null}`, "cause": `{"kind":"short_write"}`,
			})
			assertEventWriteCounts(t, reader, 2, 1, 0)
		})
	}
}

func seedDeliveryWriteReceipts(t *testing.T, conn *sqlite3.Conn, rows string) {
	t.Helper()
	eventExec(t, conn, `WITH receipts(id,run,state,disposition,evidence,method,reason,deferred,stop) AS (VALUES `+rows+`)
		INSERT INTO member_input_operations(input_id,run_id,operation_key,kind,payload_digest,created_at,updated_at,
			state,disposition,evidence_ref,delivery_method,delivery_reason,deferred_at,defer_reason,stop_cause)
		SELECT id,run,'delivery-fixture-' || id,'prompt',lower(hex(zeroblob(32))),`+sqlite3.Quote(eventTime)+`,`+sqlite3.Quote(eventTime)+`,
			state,disposition,evidence,method,reason,CASE WHEN deferred THEN `+sqlite3.Quote(eventTime)+` END,
			CASE WHEN deferred THEN 'composer_busy' END,stop FROM receipts;`)
}

func deliveryWriteStall(run RunRecord, seq int64, head, blocker, wait string) ObservedTransition {
	return ObservedTransition{
		RunID: run.RunID, EventSeq: seq, Kind: "input_delivery_stalled", ObservedAt: wait,
		EvidenceJSON: eventWriteEvidence("runner-lifecycle", 120),
		CauseJSON:    fmt.Appendf(nil, `{"kind":"input_delivery_stalled","input_id":%s,"blocked_by_input_id":%s,"waiting_since":%q}`, head, blocker, wait),
	}
}

func deliveryWriteResult(run RunRecord, seq, id int64, stage, stop string) ObservedTransition {
	cause := fmt.Sprintf(`{"kind":"input_delivery_result","input_id":%d,"stage":%q`, id, stage)
	if stop != "" {
		cause += fmt.Sprintf(`,"cause":{"kind":%q}`, stop)
	}
	return ObservedTransition{
		RunID: run.RunID, EventSeq: seq, Kind: "input_delivery_result", ObservedAt: eventTime,
		EvidenceJSON: eventWriteEvidence("runner-lifecycle", 120), CauseJSON: json.RawMessage(cause + "}"),
	}
}

func assertDeliveryWriteArchive(t *testing.T, conn *sqlite3.Conn, run RunRecord, transition ObservedTransition, reason ArchiveReason) RuntimeEventRecord {
	t.Helper()
	event := mustPersistEventWrite(t, conn, run.Owner(), transition, PersistenceLive)
	if event.NotificationState != "archived" || event.MessageID != nil || !eventViewValue(event.ArchiveReason, reason) || event.EventSeq != transition.EventSeq {
		t.Fatalf("archive result = %+v, want reason %q and no inbox message", event, reason)
	}
	view := readEventView(t, conn, event.EventID)
	original, err := OriginalTransition(view)
	if err != nil {
		t.Fatal(err)
	}
	assertEventViewJSON(t, original.CauseJSON, transition.CauseJSON)
	assertEventWriteRetry(t, conn, run.Owner(), transition, PersistenceLive, event)
	return event
}

func assertDeliveryWriteFields(t *testing.T, event RuntimeEventRecord, want map[string]string) {
	t.Helper()
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(event.PayloadJSON, &fields); err != nil {
		t.Fatal(err)
	}
	for key, value := range want {
		if got := string(fields[key]); got != value {
			t.Errorf("event %d field %s = %s, want %s", event.EventID, key, got, value)
		}
	}
}

func assertDeliveryWriteAction(t *testing.T, event RuntimeEventRecord, kind string, args []string) {
	t.Helper()
	var facts struct {
		Action struct {
			Kind string   `json:"kind"`
			Args []string `json:"inspect_argv"`
		} `json:"director_action"`
	}
	if err := json.Unmarshal(event.PayloadJSON, &facts); err != nil {
		t.Fatal(err)
	}
	if facts.Action.Kind != kind || !reflect.DeepEqual(facts.Action.Args, args) {
		t.Fatalf("event %d action = %+v, want %q with args %q", event.EventID, facts.Action, kind, args)
	}
}

func assertUnpublishedDeliveryWrite(t *testing.T, conn *sqlite3.Conn, run RunRecord, want ...UnpublishedDeliveryResult) {
	t.Helper()
	got, err := UnpublishedDeliveryResults(conn, run.RunID)
	if err != nil || len(got) != len(want) {
		t.Fatalf("unpublished results = %+v, %v; want %+v", got, err, want)
	}
	for i := range want {
		if !reflect.DeepEqual(got[i], want[i]) {
			t.Fatalf("unpublished result %d = %+v; want %+v", i, got[i], want[i])
		}
	}
}
