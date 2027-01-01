package lifecycle

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/ncruces/go-sqlite3"
)

const recoveryFixtureStart = "2026-10-26T20:00:00.000000+00:00"
const recoveryFixtureNow = "2026-10-26T20:01:00.000000+00:00"

func TestRecoveryLossPlansOriginalClosureBeforeLostEvent(t *testing.T) {
	for _, test := range []struct {
		cause   string
		missing bool
	}{
		{"runtime_path_missing", true},
		{"monitor_lost", false},
	} {
		t.Run(test.cause, func(t *testing.T) {
			conn, path, run := recoveryRowsFixture(t)
			evidence, err := broker.RunEvidence(run, "codex-exec-approval", 7)
			if err != nil {
				t.Fatal(err)
			}
			opening, inserted, err := broker.PersistTransition(conn, run.Owner(), broker.ObservedTransition{
				RunID: run.RunID, EventSeq: 1, EpisodeSeq: new(int64(1)), Kind: "interaction_opened",
				Classification: new(broker.InteractionClass("permission_request")), ObservedAt: recoveryFixtureStart, EvidenceJSON: evidence,
			}, broker.PersistenceLive)
			if err != nil || !inserted || opening.InteractionID == nil {
				t.Fatalf("opening = %+v, inserted=%t, error=%v", opening, inserted, err)
			}
			before := recoveryRowsBytes(t, path)
			status, transitions, err := recoveryLoss(conn, run, test.missing, recoveryFixtureNow)
			if err != nil || status != "lost" || len(transitions) != 2 {
				t.Fatalf("loss plan = %q, %+v, %v; want close and lost", status, transitions, err)
			}
			closure, lost := transitions[0], transitions[1]
			if closure.RunID != run.RunID || closure.EventSeq != 2 || closure.Kind != "interaction_closed" ||
				!recoveryRowsValue(closure.EpisodeSeq, 1) || !recoveryRowsValue(closure.Classification, "permission_request") ||
				!recoveryRowsValue(closure.CloseReason, "monitor_lost") || closure.ObservedAt != recoveryFixtureNow ||
				!bytes.Equal(closure.EvidenceJSON, evidence) || len(closure.CauseJSON) != 0 {
				t.Fatalf("closure did not retain the opening facts: %+v", closure)
			}
			lossEvidence, err := broker.RunEvidence(run, "runtime-recovery", 0)
			if err != nil {
				t.Fatal(err)
			}
			if lost.RunID != run.RunID || lost.EventSeq != 3 || lost.Kind != "runner_lost" || lost.ObservedAt != recoveryFixtureNow ||
				lost.EpisodeSeq != nil || lost.Classification != nil || lost.CloseReason != nil ||
				!bytes.Equal(lost.EvidenceJSON, lossEvidence) || string(lost.CauseJSON) != fmt.Sprintf(`{"kind":%q}`, test.cause) {
				t.Fatalf("lost transition = %+v; want cause %q", lost, test.cause)
			}
			assertRecoveryRowsBytes(t, path, before)
		})
	}
}

func TestTerminalOutcomePrefersDurableTerminalHistory(t *testing.T) {
	conn, _, run := recoveryRowsFixture(t)
	if got, err := terminalOutcome(conn, run); err != nil || got != nil {
		t.Fatalf("running outcome = %v, %v", got, err)
	}
	fallback := run
	fallback.Status = "failed"
	assertRecoveryTerminal(t, conn, fallback, "failed")
	fallback.RecoveryOriginStatus = new(broker.RunStatus("lost"))
	assertRecoveryTerminal(t, conn, fallback, "lost")
	appendRecoveryRowsEvent(t, conn, run, 1, "runner_exited", `{"kind":"native_exit","exit_code":17,"exit_signal":null}`, broker.PersistenceLive)
	assertRecoveryTerminal(t, conn, fallback, "exited")
	claimed := claimRecoveryRowsFixture(t, conn, run)
	appendRecoveryRowsEvent(t, conn, claimed, 2, "runner_degraded", `{"kind":"observer_error"}`, broker.PersistenceRecovery)
	assertRecoveryTerminal(t, conn, claimed, "exited")
	appendRecoveryRowsEvent(t, conn, claimed, 3, "runner_lost", `{"kind":"monitor_lost"}`, broker.PersistenceRecovery)
	assertRecoveryTerminal(t, conn, claimed, "lost")
	if status, transitions, err := recoveryLoss(conn, claimed, true, recoveryFixtureNow); err != nil || status != "lost" || len(transitions) != 0 {
		t.Fatalf("already terminal loss plan = %q, %+v, %v; want no new transitions", status, transitions, err)
	}
}

func TestMissingRecoveryRowsRollBackAllResultsAndPreserveTerminalHistory(t *testing.T) {
	conn, path, run := recoveryRowsFixture(t)
	first := appendRecoveryRowsEvent(t, conn, run, 1, "runner_exited", `{"kind":"native_exit","exit_code":17,"exit_signal":null}`, broker.PersistenceLive)
	priorRun := readRecoveryRowsRun(t, conn, run.RunID)
	if !recoveryRowsValue(priorRun.EndedAt, recoveryFixtureStart) || !recoveryRowsValue(priorRun.ExitCode, 17) {
		t.Fatalf("native exit fixture = %+v", priorRun)
	}
	queued, cancelled, uncertain := seedRecoveryRowsReceipts(t, conn, run.RunID)
	reader := pendingOpen(t, path)
	firstMessage := readRecoveryRowsMessage(t, reader, first)
	priorCancellation := readRecoveryRowsReceipt(t, reader, cancelled)
	priorReconciliation := readRecoveryRowsReceipt(t, reader, uncertain)
	before := recoveryRowsBytes(t, path)
	for _, fault := range []string{"reject later result", "retry"} {
		if fault == "reject later result" {
			pendingExec(t, conn, `CREATE TEMP TRIGGER reject_recovery_result BEFORE INSERT ON member_runtime_events
				WHEN NEW.kind='input_delivery_result' AND NEW.event_seq=3 BEGIN SELECT RAISE(ABORT,'later recovery result refused'); END;`)
		}
		tx, err := conn.BeginImmediate()
		if err != nil {
			t.Fatal(err)
		}
		rollbackRecoveryRowsOnFailure(t, conn, tx)
		target, transitions, err := recoveryLoss(conn, priorRun, true, recoveryFixtureNow)
		if err != nil || target != "exited" || len(transitions) != 0 {
			t.Fatalf("terminal recovery loss plan = %q, %+v, %v", target, transitions, err)
		}
		claimed := claimRecoveryRowsFixture(t, conn, priorRun)
		got, err := reconcileMissingRecoveryRows(conn, claimed, target, transitions, recoveryRowsClock)
		if conn.GetAutocommit() {
			t.Fatal("missing-runtime persistence ended the caller's transaction")
		}
		assertRecoveryRowsHistory(t, reader, run.RunID, "runner_exited")
		assertRecoveryRowsReceipt(t, reader, queued, "ready", "queued", "interaction_open")
		if fault == "reject later result" {
			if err == nil || !strings.Contains(err.Error(), "later recovery result refused") {
				t.Fatalf("faulted reconcile = %+v, %v", got, err)
			}
			if err := tx.Rollback(); err != nil {
				t.Fatal(err)
			}
			pendingExec(t, conn, `DROP TRIGGER reject_recovery_result`)
			assertRecoveryRowsBytes(t, path, before)
			assertRecoveryRowsHistory(t, reader, run.RunID, "runner_exited")
			assertRecoveryRowsReceipt(t, reader, queued, "ready", "queued", "interaction_open")
			if stored := readRecoveryRowsRun(t, reader, run.RunID); stored.Owner() != priorRun.Owner() {
				t.Fatalf("rollback published takeover: %+v", stored.Owner())
			}
			continue
		}
		if err != nil {
			t.Fatal(err)
		}
		if err := tx.Commit(); err != nil {
			t.Fatal(err)
		}
		current := readRecoveryRowsRun(t, reader, run.RunID)
		if !reflect.DeepEqual(current, got) || current.Owner() != claimed.Owner() || current.Status != "exited" || current.CleanupState != "complete" ||
			!recoveryRowsValue(current.ExitCode, 17) || !recoveryRowsValue(current.EndedAt, recoveryFixtureStart) ||
			string(current.CleanupDiagnosticsJSON) != `["prior cleanup note","runtime_path_missing"]` {
			t.Fatalf("recovered terminal run = %+v", current)
		}
	}
	assertRecoveryRowsHistory(t, reader, run.RunID, "runner_exited", "input_delivery_result", "input_delivery_result")
	assertRecoveryRowsReceipt(t, reader, queued, "settled", "not_submitted", "runner_lost")
	if got := readRecoveryRowsReceipt(t, reader, cancelled); !reflect.DeepEqual(got, priorCancellation) {
		t.Fatalf("recovery changed an explicitly cancelled receipt: %+v", got)
	}
	if got := readRecoveryRowsReceipt(t, reader, uncertain); !reflect.DeepEqual(got, priorReconciliation) {
		t.Fatalf("recovery changed a reconciled uncertain receipt: %+v", got)
	}
	assertRecoveryRowsResult(t, reader, run.RunID, 2, queued, "zero_bytes", "", "not_submitted", "runner_lost")
	assertRecoveryRowsResult(t, reader, run.RunID, 3, uncertain, "unknown", "short_write", "uncertain", "")
	view, err := broker.GetEvent(reader, first.EventID)
	if err != nil || !reflect.DeepEqual(view.Event, first) || readRecoveryRowsMessage(t, reader, view.Event) != firstMessage {
		t.Fatalf("prior terminal event or inbox message changed: %+v, %v", view.Event, err)
	}
}

func TestRetainedRecoveryCommitsQueueWithFirstResultAndResumesPrefix(t *testing.T) {
	conn, path, run := recoveryRowsFixture(t)
	reader := pendingOpen(t, path)
	queued, cancelled, uncertain := seedRecoveryRowsReceipts(t, conn, run.RunID)
	claimed := claimRecoveryRowsFixture(t, conn, run)
	lost := appendRecoveryRowsEvent(t, conn, claimed, 1, "runner_lost", `{"kind":"monitor_lost"}`, broker.PersistenceRecovery)
	lostMessage := readRecoveryRowsMessage(t, reader, lost)
	before := recoveryRowsBytes(t, path)
	for _, seq := range []int64{2, 3} {
		pendingExec(t, conn, fmt.Sprintf(`CREATE TEMP TRIGGER reject_recovery_result BEFORE INSERT ON member_runtime_events
			WHEN NEW.kind='input_delivery_result' AND NEW.event_seq=%d BEGIN SELECT RAISE(ABORT,'recovery prefix refused'); END;`, seq))
		_, err := publishRecoveryResults(conn, claimed.Owner(), time.Now().Add(5*time.Second), time.Now, recoveryRowsClock)
		if err == nil || !strings.Contains(err.Error(), "recovery prefix refused") || !conn.GetAutocommit() {
			t.Fatalf("publication fault at sequence %d: %v", seq, err)
		}
		pendingExec(t, conn, `DROP TRIGGER reject_recovery_result`)
		if seq == 2 {
			assertRecoveryRowsBytes(t, path, before)
			assertRecoveryRowsHistory(t, reader, run.RunID, "runner_lost")
			assertRecoveryRowsReceipt(t, reader, queued, "ready", "queued", "interaction_open")
		} else {
			assertRecoveryRowsHistory(t, reader, run.RunID, "runner_lost", "input_delivery_result")
			assertRecoveryRowsReceipt(t, reader, queued, "settled", "not_submitted", "runner_lost")
		}
	}
	prefix := assertRecoveryRowsResult(t, reader, run.RunID, 2, queued, "zero_bytes", "", "not_submitted", "runner_lost")
	prefixMessage := readRecoveryRowsMessage(t, reader, prefix)
	beforeRetry := recoveryRowsBytes(t, path)
	stale := claimed.Owner()
	stale.OwnerEpoch--
	if _, err := publishRecoveryResults(conn, stale, time.Now().Add(5*time.Second), time.Now, recoveryRowsClock); err == nil {
		t.Fatal("the previous owner resumed publication")
	}
	assertRecoveryRowsBytes(t, path, beforeRetry)
	if settled, err := publishRecoveryResults(conn, claimed.Owner(), time.Now().Add(5*time.Second), time.Now, recoveryRowsClock); err != nil || !settled {
		t.Fatalf("publication retry = %t, %v", settled, err)
	}
	assertRecoveryRowsHistory(t, reader, run.RunID, "runner_lost", "input_delivery_result", "input_delivery_result")
	assertRecoveryRowsResult(t, reader, run.RunID, 3, uncertain, "unknown", "short_write", "uncertain", "")
	assertRecoveryRowsReceipt(t, reader, cancelled, "settled", "not_submitted", "method_unrecorded")
	for _, previous := range []struct {
		event   broker.RuntimeEventRecord
		message broker.Message
	}{{lost, lostMessage}, {prefix, prefixMessage}} {
		view, err := broker.GetEvent(reader, previous.event.EventID)
		if err != nil || !reflect.DeepEqual(view.Event, previous.event) || readRecoveryRowsMessage(t, reader, view.Event) != previous.message {
			t.Fatalf("recovery changed committed event %d or its inbox message", previous.event.EventID)
		}
	}
	beforeNoOp := recoveryRowsBytes(t, path)
	if settled, err := publishRecoveryResults(conn, claimed.Owner(), time.Now().Add(5*time.Second), time.Now, recoveryRowsClock); err != nil || settled {
		t.Fatalf("already published result = %t, %v; want no new work", settled, err)
	}
	assertRecoveryRowsBytes(t, path, beforeNoOp)
	if current := readRecoveryRowsRun(t, reader, run.RunID); current.CleanupState != "incomplete" {
		t.Fatalf("publication completed cleanup before host completion: %+v", current)
	}
	tx, err := conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	rollbackRecoveryRowsOnFailure(t, conn, tx)
	diagnostics := []json.RawMessage{json.RawMessage(`"prior cleanup note"`), json.RawMessage(`"retained cleanup completed"`)}
	finished, err := finishRecoveryRows(conn, claimed, "lost", diagnostics, recoveryFixtureNow)
	if err != nil || conn.GetAutocommit() {
		t.Fatalf("finish retained cleanup = %+v, %v", finished, err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	if got := readRecoveryRowsRun(t, reader, run.RunID); !reflect.DeepEqual(got, finished) || got.Status != "lost" || got.CleanupState != "complete" ||
		!recoveryRowsValue(got.EndedAt, recoveryFixtureNow) || string(got.CleanupDiagnosticsJSON) != `["prior cleanup note","retained cleanup completed"]` {
		t.Fatalf("retained cleanup committed incorrect run: %+v", got)
	}
}

func recoveryRowsFixture(t *testing.T) (*sqlite3.Conn, string, broker.RunRecord) {
	t.Helper()
	conn, path, spec, settings := pendingFixture(t)
	registered, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if err != nil || registered == nil {
		t.Fatalf("register recovery fixture: %+v, %v", registered, err)
	}
	pendingExec(t, conn, fmt.Sprintf(`UPDATE member_runs SET status='running',owner_epoch=2,owner_kind='runner',
		owner_start_identity='fixture-runner',cleanup_diagnostics_json='["prior cleanup note"]' WHERE run_id=%d;`, registered.Run.RunID))
	return conn, path, readRecoveryRowsRun(t, conn, registered.Run.RunID)
}

func claimRecoveryRowsFixture(t *testing.T, conn *sqlite3.Conn, run broker.RunRecord) broker.RunRecord {
	t.Helper()
	pendingExec(t, conn, fmt.Sprintf(`UPDATE member_runs SET owner_epoch=owner_epoch+1,owner_kind='reconciler',owner_pid=owner_pid+1,
		owner_start_identity='fixture-reconciler',recovery_origin_status=COALESCE(recovery_origin_status,status),status='recovering'
		WHERE run_id=%d;`, run.RunID))
	return readRecoveryRowsRun(t, conn, run.RunID)
}

func seedRecoveryRowsReceipts(t *testing.T, conn *sqlite3.Conn, runID int64) (queued, cancelled, uncertain int64) {
	t.Helper()
	pendingExec(t, conn, fmt.Sprintf(`INSERT INTO member_input_operations(input_id,run_id,operation_key,kind,payload_digest,state,
		created_at,updated_at,disposition,evidence_ref,delivery_method,deferred_at,defer_reason,stop_cause) VALUES
		(11,%[1]d,'queued','prompt',lower(hex(zeroblob(32))),'ready',%[2]s,%[2]s,NULL,NULL,NULL,%[2]s,'interaction_open',NULL),
		(12,%[1]d,'cancelled','prompt',lower(hex(zeroblob(32))),'settled',%[2]s,%[2]s,'not_submitted','audit:cancelled',NULL,%[2]s,'interaction_open',NULL),
		(13,%[1]d,'uncertain','exec',lower(hex(zeroblob(32))),'settled',%[2]s,%[2]s,'not_submitted','audit:short-write','profile',%[2]s,'interaction_open','short_write');`,
		runID, sqlite3.Quote(recoveryFixtureStart)))
	return 11, 12, 13
}

func appendRecoveryRowsEvent(t *testing.T, conn *sqlite3.Conn, run broker.RunRecord, seq int64, kind broker.RuntimeEventKind, cause string, mode broker.PersistenceMode) broker.RuntimeEventRecord {
	t.Helper()
	evidence, err := broker.RunEvidence(run, "fixture-recovery", 0)
	if err != nil {
		t.Fatal(err)
	}
	event, inserted, err := broker.PersistTransition(conn, run.Owner(), broker.ObservedTransition{
		RunID: run.RunID, EventSeq: seq, Kind: kind, ObservedAt: recoveryFixtureStart,
		EvidenceJSON: evidence, CauseJSON: json.RawMessage(cause),
	}, mode)
	if err != nil || !inserted {
		t.Fatalf("seed recovery event %s = %+v, %t, %v", kind, event, inserted, err)
	}
	return event
}

func assertRecoveryRowsHistory(t *testing.T, conn *sqlite3.Conn, runID int64, want ...string) {
	t.Helper()
	stmt, _, err := conn.Prepare(`SELECT kind FROM member_runtime_events WHERE run_id=?1 ORDER BY event_seq`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.BindInt64(1, runID); err != nil {
		t.Fatal(err)
	}
	var got []string
	for stmt.Step() {
		got = append(got, stmt.ColumnText(0))
	}
	if err := stmt.Err(); err != nil || !slices.Equal(got, want) {
		t.Fatalf("recovery history = %v, %v; want %v", got, err, want)
	}
}

func assertRecoveryRowsResult(t *testing.T, conn *sqlite3.Conn, runID, seq, inputID int64, stage, cause, status, reason string) broker.RuntimeEventRecord {
	t.Helper()
	stmt, _, err := conn.Prepare(fmt.Sprintf(`SELECT event_id FROM member_runtime_events WHERE run_id=%d AND event_seq=%d`, runID, seq))
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() {
		t.Fatalf("read result event for run %d sequence %d: %v", runID, seq, stmt.Err())
	}
	eventID := stmt.ColumnInt64(0)
	if err := stmt.Close(); err != nil {
		t.Fatal(err)
	}
	view, err := broker.GetEvent(conn, eventID)
	if err != nil || view.Event.Kind != "input_delivery_result" {
		t.Fatalf("verified result event = %+v, %v", view.Event, err)
	}
	var payload struct {
		InputID int64  `json:"input_id"`
		Stage   string `json:"stage"`
		Cause   *struct {
			Kind string `json:"kind"`
		} `json:"cause"`
		Delivery struct {
			Status string  `json:"status"`
			Method *string `json:"method"`
			Reason *string `json:"reason"`
		} `json:"delivery"`
	}
	if err := json.Unmarshal(view.Event.PayloadJSON, &payload); err != nil {
		t.Fatal(err)
	}
	if payload.InputID != inputID || payload.Stage != stage || payload.Delivery.Status != status ||
		(cause == "" && payload.Cause != nil) || (cause != "" && (payload.Cause == nil || payload.Cause.Kind != cause)) ||
		(reason == "" && payload.Delivery.Reason != nil) || (reason != "" && !recoveryRowsValue(payload.Delivery.Reason, reason)) ||
		(status == "uncertain" && !recoveryRowsValue(payload.Delivery.Method, "profile")) ||
		(status != "uncertain" && payload.Delivery.Method != nil) {
		t.Fatalf("result for input %d = %s", inputID, view.Event.PayloadJSON)
	}
	readRecoveryRowsMessage(t, conn, view.Event)
	return view.Event
}

func assertRecoveryRowsReceipt(t *testing.T, conn *sqlite3.Conn, inputID int64, state broker.InputState, status broker.DeliveryStatus, reason string) {
	t.Helper()
	receipt := readRecoveryRowsReceipt(t, conn, inputID)
	if receipt.State != state {
		t.Fatalf("input %d = %+v; want state %s", inputID, receipt, state)
	}
	delivery := receipt.Delivery()
	if delivery.Status != status || (reason == "" && delivery.Reason != nil) || (reason != "" && !recoveryRowsValue(delivery.Reason, reason)) {
		t.Fatalf("input %d delivery = %+v; want %s with reason %q", inputID, delivery, status, reason)
	}
}

func readRecoveryRowsReceipt(t *testing.T, conn *sqlite3.Conn, inputID int64) broker.InputOperation {
	t.Helper()
	receipt, err := broker.GetInput(conn, inputID)
	if err != nil {
		t.Fatal(err)
	}
	return receipt
}

func readRecoveryRowsMessage(t *testing.T, conn *sqlite3.Conn, event broker.RuntimeEventRecord) broker.Message {
	t.Helper()
	if event.NotificationState != "inbox" || event.MessageID == nil {
		t.Fatalf("event %d has no inbox message: %+v", event.EventID, event)
	}
	message, err := broker.GetMessage(conn, *event.MessageID)
	if err != nil || message.Text != string(event.PayloadJSON) {
		t.Fatalf("event %d inbox message = %+v, %v", event.EventID, message, err)
	}
	return message
}

func readRecoveryRowsRun(t *testing.T, conn *sqlite3.Conn, runID int64) broker.RunRecord {
	t.Helper()
	run, err := broker.GetRun(conn, runID)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

func assertRecoveryTerminal(t *testing.T, conn *sqlite3.Conn, run broker.RunRecord, want broker.RunStatus) {
	t.Helper()
	if got, err := terminalOutcome(conn, run); err != nil || !recoveryRowsValue(got, want) {
		t.Fatalf("terminal outcome = %v, %v; want %s", got, err, want)
	}
}

func rollbackRecoveryRowsOnFailure(t *testing.T, conn *sqlite3.Conn, tx sqlite3.Txn) {
	t.Helper()
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
}

func recoveryRowsBytes(t *testing.T, path string) []byte {
	t.Helper()
	bytes, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return bytes
}

func assertRecoveryRowsBytes(t *testing.T, path string, want []byte) {
	t.Helper()
	if !bytes.Equal(recoveryRowsBytes(t, path), want) {
		t.Fatal("unexpected changes to durable recovery rows")
	}
}

func recoveryRowsValue[T comparable](value *T, want T) bool { return value != nil && *value == want }

func recoveryRowsClock() string { return recoveryFixtureNow }
