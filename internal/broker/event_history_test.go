package broker

import (
	"fmt"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

const historyEventTime = "2026-10-26T10:01:00.000000+00:00"

const syncHistoryMessage = `UPDATE messages SET text=(SELECT payload_json FROM member_runtime_events WHERE event_id=52) WHERE message_id=62;`

func TestVerifiedMessageEventIDChecksInteractionClosure(t *testing.T) {
	for _, test := range []struct{ name, mutation string }{
		{"closed time differs", `UPDATE member_interactions SET closed_at=opened_at WHERE interaction_id=41;`},
		{"close reason differs", `UPDATE member_interactions SET close_reason='superseded' WHERE interaction_id=41;`},
		{"interactive event without an interaction", `UPDATE member_runtime_events SET interaction_id=NULL WHERE event_id=52;`},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, _ := eventFixture(t)
			eventExec(t, conn, `UPDATE member_interactions SET closed_at=`+sqlite3.Quote(historyEventTime)+`, close_reason='not_visible' WHERE interaction_id=41;`)
			addHistoryEvent(t, conn, "interaction_closed", "41", `'permission_request'`, "runner_screen", `, 'close_reason','not_visible'`, "NULL")
			eventAssertBound(t, conn)
			assertHistoryBound(t, conn)
			eventExec(t, conn, test.mutation)
			assertHistoryRejected(t, conn)
		})
	}
}

func TestVerifiedMessageEventIDChecksLifecycleCause(t *testing.T) {
	for _, test := range []struct{ kind, name, cause, mutation string }{
		{
			"runner_lost", "mismatched cause kind", `{"kind":"monitor_lost"}`,
			`UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.cause.kind','observer_error') WHERE event_id=52;`,
		},
		{
			"runner_exited", "missing native status", `{"kind":"native_exit","exit_code":null,"exit_signal":15}`,
			`UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.cause.exit_signal',NULL) WHERE event_id=52;`,
		},
		{
			"runner_degraded", "invalid gap timestamp", `{"kind":"storage_pressure","gap_count":2,"gap_started_at":"2026-10-26T10:00:00Z","gap_ended_at":null}`,
			`UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.cause.gap_started_at','not a timestamp') WHERE event_id=52;`,
		},
		{
			"runner_degraded", "unsanitized rejection diagnostic", `{"kind":"event_rejected","rejected_kind":"interaction_opened","rejected_observed_at":"2026-10-26T10:00:00Z","error":"evidence rejected"}`,
			`UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.cause.error','one line'||char(10)||'another line') WHERE event_id=52;`,
		},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, _ := eventFixture(t)
			addHistoryEvent(t, conn, test.kind, "NULL", "NULL", "runner_lifecycle", `, 'cause', json(`+sqlite3.Quote(test.cause)+`)`, "NULL")
			assertHistoryBound(t, conn)
			eventExec(t, conn, test.mutation+syncHistoryMessage)
			assertHistoryRejected(t, conn)
		})
	}
}

func TestVerifiedMessageEventIDChecksStalledReceiptHistory(t *testing.T) {
	for _, test := range []struct{ name, receipt, ids, action, instruction, argv, mutation string }{
		{
			name:        "deferred head can settle after notification",
			receipt:     `'ready',NULL,NULL,NULL,NULL,created_at,'composer_busy',NULL`,
			ids:         `, 'input_id',71,'blocked_by_input_id',NULL`,
			action:      "review_stalled_delivery",
			instruction: "Verify the editor before resuming delivery.",
			argv:        `'cafleet','member','capture','12'`,
			mutation:    `UPDATE member_input_operations SET run_id=32 WHERE input_id=71;`,
		},
		{
			name:        "immediate uncertain blocker can settle after notification",
			receipt:     `'uncertain',NULL,NULL,'profile',NULL,NULL,NULL,'write_failed'`,
			ids:         `, 'input_id',NULL,'blocked_by_input_id',71`,
			action:      "reconcile_uncertain_input",
			instruction: "Inspect the uncertain input and the member's pane before reconciliation.",
			argv:        `'cafleet','input','show','71'`,
			mutation:    `UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.input_id',71) WHERE event_id=52;`,
		},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, path := eventFixture(t)
			addHistoryReceipt(t, conn, test.receipt)
			fields := test.ids + `, 'waiting_since',` + sqlite3.Quote(eventTime)
			action := fmt.Sprintf(`json_object('kind',%s,'instruction',%s,'inspect_argv',json_array(%s,'--json','--database-url',%s))`,
				sqlite3.Quote(test.action), sqlite3.Quote(test.instruction), test.argv, sqlite3.Quote("sqlite:///"+path))
			addHistoryEvent(t, conn, "input_delivery_stalled", "NULL", "NULL", "runner_lifecycle", fields, action)
			assertHistoryBound(t, conn)
			eventExec(t, conn, `UPDATE member_input_operations SET state='settled',
				disposition=CASE WHEN delivery_method IS NULL THEN 'not_submitted' ELSE 'submitted' END,
				evidence_ref='operator:pane' WHERE input_id=71;`)
			assertHistoryBound(t, conn)
			eventExec(t, conn, test.mutation+syncHistoryMessage)
			assertHistoryRejected(t, conn)
		})
	}
}

func TestVerifiedMessageEventIDChecksPublishedDeliveryResult(t *testing.T) {
	for _, test := range []struct{ name, receipt, projection, stage, cause, settlement, mutation string }{
		{
			name:       "submitted result survives later contrary disposition with evidence",
			receipt:    `'accepted',NULL,NULL,'profile',NULL,created_at,'composer_busy',NULL`,
			projection: `{"status":"submitted","method":"profile","reason":null}`,
			stage:      "submitted",
			settlement: `UPDATE member_input_operations SET state='settled',disposition='not_submitted',evidence_ref='operator:pane' WHERE input_id=71;`,
			mutation:   `UPDATE member_input_operations SET evidence_ref=NULL WHERE input_id=71;`,
		},
		{
			name:       "uncertain result retains original stop cause after reconciliation",
			receipt:    `'uncertain',NULL,NULL,'profile',NULL,created_at,'composer_busy','short_write'`,
			projection: `{"status":"uncertain","method":"profile","reason":null}`,
			stage:      "partial",
			cause:      `, 'cause',json('{"kind":"short_write"}')`,
			settlement: `UPDATE member_input_operations SET state='settled',disposition='submitted',evidence_ref='operator:pane' WHERE input_id=71;`,
			mutation:   `UPDATE member_input_operations SET stop_cause='write_failed' WHERE input_id=71;`,
		},
		{
			name:       "automatic cancellation records zero bytes",
			receipt:    `'settled','not_submitted',NULL,NULL,'runner_lost',created_at,'composer_busy',NULL`,
			projection: `{"status":"not_submitted","method":null,"reason":"runner_lost"}`,
			stage:      "zero_bytes",
			mutation:   `UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.stage','partial') WHERE event_id=52;`,
		},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, _ := eventFixture(t)
			addHistoryReceipt(t, conn, test.receipt)
			fields := test.cause + `, 'input_id',71,'delivery',json(` + sqlite3.Quote(test.projection) + `),'stage',` + sqlite3.Quote(test.stage)
			addHistoryEvent(t, conn, "input_delivery_result", "NULL", "NULL", "runner_lifecycle", fields, "NULL")
			assertHistoryBound(t, conn)
			if test.settlement != "" {
				eventExec(t, conn, test.settlement)
				assertHistoryBound(t, conn)
			}
			eventExec(t, conn, test.mutation+syncHistoryMessage)
			assertHistoryRejected(t, conn)
		})
	}
}

func addHistoryEvent(t *testing.T, conn *sqlite3.Conn, kind, interaction, classification, source, fields, action string) {
	t.Helper()
	eventExec(t, conn, fmt.Sprintf(`
		INSERT INTO member_runtime_events(event_id,run_id,event_seq,interaction_id,kind,observed_at,payload_json,message_id)
		VALUES (52,31,2,%[1]s,%[2]s,%[3]s,json_object(
			'event_id',52,'run_id',31,'event_seq',2,'member_id',12,'fleet_id',1,'director_member_id',11,
			'kind',%[2]s,'interaction_id',%[1]s,'classification',%[4]s,
			'observed_at',%[3]s,'source',%[5]s,'evidence',json((SELECT evidence_json FROM member_interactions WHERE interaction_id=41))
			%[6]s, 'director_action',%[7]s),62);`, interaction, sqlite3.Quote(kind), sqlite3.Quote(historyEventTime),
		classification, sqlite3.Quote(source), fields, action)+syncHistoryMessage)
}

func addHistoryReceipt(t *testing.T, conn *sqlite3.Conn, receipt string) {
	t.Helper()
	eventExec(t, conn, `
		INSERT INTO member_input_operations(input_id,run_id,operation_key,kind,payload_digest,created_at,updated_at,
			state,disposition,evidence_ref,delivery_method,delivery_reason,deferred_at,defer_reason,stop_cause)
		SELECT 71,31,'history-fixture','prompt',lower(hex(zeroblob(32))),created_at,created_at,`+receipt+`
		FROM messages WHERE message_id=62;`)
}

func assertHistoryBound(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	_, id, err := eventRead(t, conn, 62)
	if err != nil || id == nil || *id != 52 {
		t.Fatalf("historical message did not verify as event 52: id=%v error=%v", id, err)
	}
}

func assertHistoryRejected(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	_, id, err := eventRead(t, conn, 62)
	if err == nil || id != nil {
		t.Fatalf("inconsistent history retained its event association: id=%v error=%v", id, err)
	}
}
