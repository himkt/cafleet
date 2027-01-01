package broker

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestGetInputProjectsPersistedDeliveryStates(t *testing.T) {
	for _, test := range []struct{ name, receipt, want string }{
		{"ready held", `'ready',NULL,NULL,NULL,NULL,NULL,NULL,NULL`, `{"status":"held","method":null,"reason":"zero_bytes_ready"}`},
		{"deferred ready", `'ready',NULL,NULL,NULL,NULL,created_at,'interaction_open',NULL`, `{"status":"queued","method":null,"reason":"interaction_open"}`},
		{"in progress", `'in_progress',NULL,NULL,'profile',NULL,NULL,NULL,NULL`, `{"status":"uncertain","method":"profile","reason":null}`},
		{"partial write", `'uncertain',NULL,NULL,'profile',NULL,created_at,'composer_busy','short_write'`, `{"status":"uncertain","method":"profile","reason":null}`},
		{"accepted", `'accepted',NULL,NULL,'profile',NULL,NULL,NULL,NULL`, `{"status":"submitted","method":"profile","reason":null}`},
		{"settled submitted", `'settled','submitted','audit:screen','profile',NULL,NULL,NULL,'submit_unconfirmed'`, `{"status":"submitted","method":"profile","reason":null}`},
		{"abandoned uncertain", `'settled','abandoned_uncertain','audit:screen','profile',NULL,NULL,NULL,'write_failed'`, `{"status":"uncertain","method":"profile","reason":null}`},
		{"settled not submitted with method", `'settled','not_submitted','audit:screen','profile',NULL,NULL,NULL,'short_write'`, `{"status":"not_submitted","method":"profile","reason":null}`},
		{"automatic queued cancellation", `'settled','not_submitted',NULL,NULL,'runner_lost',created_at,'composer_busy',NULL`, `{"status":"not_submitted","method":null,"reason":"runner_lost"}`},
		{"settled before method selection", `'settled','not_submitted','audit:screen',NULL,NULL,created_at,'composer_busy',NULL`, `{"status":"not_submitted","method":null,"reason":"method_unrecorded"}`},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, _ := eventFixture(t)
			addHistoryReceipt(t, conn, test.receipt)
			assertInputDeliveryJSON(t, readInputReceipt(t, conn, 71), test.want)
		})
	}
}

func TestGetInputPreservesOriginalRunAndReceiptProvenance(t *testing.T) {
	conn, path := eventFixture(t)
	addHistoryReceipt(t, conn, `'settled','not_submitted','audit:pane','profile',NULL,created_at,'interaction_open','short_write'`)
	const settledAt = "2026-10-26T10:02:00.000000+00:00"
	digest := strings.Repeat("d", 64)
	eventExec(t, conn, `UPDATE member_input_operations SET kind='exec',operation_key='receipt:original',
		updated_at=`+sqlite3.Quote(settledAt)+`,payload_digest=`+sqlite3.Quote(digest)+` WHERE input_id=71;
		UPDATE member_runs SET status='lost' WHERE run_id=31;`)
	addRun(t, conn, 33, 12, "running")
	before := readEventViewDB(t, path)
	reader := eventOpen(t, path)
	got := readInputReceipt(t, reader, 71)
	want := InputOperation{
		InputID: 71, RunID: 31, OperationKey: "receipt:original", Kind: "exec", PayloadDigest: digest,
		State: "settled", CreatedAt: eventTime, UpdatedAt: settledAt,
		Disposition: inputReadPtr[InputDisposition]("not_submitted"), EvidenceRef: inputReadPtr("audit:pane"),
		DeliveryMethod: inputReadPtr[DeliveryMethod]("profile"), DeferredAt: inputReadPtr(eventTime),
		DeferReason: inputReadPtr("interaction_open"), StopCause: inputReadPtr[StopCause]("short_write"),
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("historical receipt = %+v; want %+v", got, want)
	}
	assertInputDeliveryJSON(t, got, `{"status":"not_submitted","method":"profile","reason":null}`)
	if !reader.GetAutocommit() {
		t.Fatal("standalone receipt lookup left a transaction open")
	}
	assertEventViewDBUnchanged(t, path, before)
}

func TestGetInputRejectsCorruptRowsAndMissingParents(t *testing.T) {
	const unknownDelivery = "invalid stored value for member_input_operations.delivery_method: unknown stored delivery combination"
	for _, test := range []struct{ name, mutation, want string }{
		{"missing receipt", `DELETE FROM member_input_operations WHERE input_id=71;`, "Input 71 not found"},
		{"unknown kind", `UPDATE member_input_operations SET kind='other' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.kind: other"},
		{"unknown state", `UPDATE member_input_operations SET state='other' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.state: other"},
		{"unknown disposition", `UPDATE member_input_operations SET state='settled',disposition='other' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.disposition: other"},
		{"unknown stop cause", `UPDATE member_input_operations SET state='uncertain',stop_cause='other' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.stop_cause: other"},
		{"unknown delivery method", `UPDATE member_input_operations SET delivery_method='other' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.delivery_method: other"},
		{"ready with a selected method", `UPDATE member_input_operations SET state='ready' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.delivery_method: a ready input has no selected method"},
		{"accepted receipt with a stop cause", `UPDATE member_input_operations SET state='accepted',stop_cause='short_write' WHERE input_id=71;`,
			"invalid stored value for member_input_operations.stop_cause: a stop cause requires an uncertain or settled input"},
		{"missing recorded profile", `UPDATE member_input_operations SET state='uncertain',delivery_method=NULL WHERE input_id=71;`, unknownDelivery},
		{"reason accompanies recorded profile", `UPDATE member_input_operations SET delivery_reason='runner_lost' WHERE input_id=71;`, unknownDelivery},
		{"settled receipt missing disposition", `UPDATE member_input_operations SET state='settled' WHERE input_id=71;`, unknownDelivery},
		{"operation key has SQLite BLOB type", `UPDATE member_input_operations SET operation_key=x'666f6f' WHERE input_id=71;`,
			"database error: Invalid column type Blob at index: 2, name: operation_key"},
		{"missing run", `UPDATE member_input_operations SET run_id=999 WHERE input_id=71;`, "Run 999 not found"},
		{"invalid referenced run", `UPDATE member_runs SET database_identity_json='{}' WHERE run_id=31;`,
			"invalid stored value for database_identity_json: canonical_path required"},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, path := eventFixture(t)
			addHistoryReceipt(t, conn, `'in_progress',NULL,NULL,'profile',NULL,NULL,NULL,NULL`)
			eventExec(t, conn, `PRAGMA foreign_keys=OFF; PRAGMA ignore_check_constraints=ON;`+test.mutation+
				`PRAGMA ignore_check_constraints=OFF; PRAGMA foreign_keys=ON;`)
			before := readEventViewDB(t, path)
			assertInputReadError(t, conn, 71, test.want)
			if !conn.GetAutocommit() {
				t.Fatal("failed standalone receipt lookup left a transaction open")
			}
			assertEventViewDBUnchanged(t, path, before)
		})
	}
}

func TestGetInputUsesCallerSnapshotForReceiptAndReferencedRun(t *testing.T) {
	conn, path := eventFixture(t)
	eventExec(t, conn, `PRAGMA journal_mode=WAL;`)
	addHistoryReceipt(t, conn, `'ready',NULL,NULL,NULL,NULL,created_at,'composer_busy',NULL`)
	peer := eventOpen(t, path)
	run, err := GetRun(peer, 31)
	if err != nil {
		t.Fatal(err)
	}
	tx := conn.Begin()
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
	queued := readInputReceipt(t, conn, 71)
	assertInputDeliveryJSON(t, queued, `{"status":"queued","method":null,"reason":"composer_busy"}`)
	eventExec(t, peer, `BEGIN IMMEDIATE;
		UPDATE member_input_operations SET state='accepted',delivery_method='profile' WHERE input_id=71;
		UPDATE member_runs SET database_identity_json='{}' WHERE run_id=31;
		COMMIT;`)
	if got := readInputReceipt(t, conn, 71); !reflect.DeepEqual(got, queued) {
		t.Fatalf("nested read observed a different receipt: %+v; want %+v", got, queued)
	}
	assertInputReadError(t, conn, 999, "Input 999 not found")
	if conn.GetAutocommit() {
		t.Fatal("nested receipt lookup ended the caller's transaction")
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	assertInputReadError(t, conn, 71, "invalid stored value for database_identity_json: canonical_path required")

	eventExec(t, peer, `UPDATE member_runs SET database_identity_json=`+sqlite3.Quote(run.DatabaseIdentityJSON)+` WHERE run_id=31;`)
	accepted := readInputReceipt(t, conn, 71)
	if accepted.State != "accepted" || !reflect.DeepEqual(accepted.DeferredAt, queued.DeferredAt) || !reflect.DeepEqual(accepted.DeferReason, queued.DeferReason) {
		t.Fatalf("accepted receipt lost its queue provenance: %+v", accepted)
	}
	assertInputDeliveryJSON(t, accepted, `{"status":"submitted","method":"profile","reason":null}`)
}

func readInputReceipt(t *testing.T, conn *sqlite3.Conn, id int64) InputOperation {
	t.Helper()
	got, err := GetInput(conn, id)
	if err != nil {
		t.Fatalf("read input %d: %v", id, err)
	}
	return got
}

func assertInputReadError(t *testing.T, conn *sqlite3.Conn, id int64, want string) {
	t.Helper()
	got, err := GetInput(conn, id)
	if err == nil || err.Error() != want || !reflect.DeepEqual(got, InputOperation{}) {
		t.Fatalf("read input %d = %+v, %v; want an empty receipt and %q", id, got, err, want)
	}
}

func assertInputDeliveryJSON(t *testing.T, input InputOperation, want string) {
	t.Helper()
	got, err := json.Marshal(input.Delivery())
	if err != nil || string(got) != want {
		t.Fatalf("receipt %d delivery = %s, %v; want %s", input.InputID, got, err, want)
	}
}

func inputReadPtr[T any](value T) *T { return &value }
