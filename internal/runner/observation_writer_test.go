package runner

import (
	"encoding/json"
	"fmt"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const observationWriteStart = "2027-01-01T00:00:00.000000+00:00"
const observationWriteGap = "2027-01-01T00:00:01.000000+00:00"
const observationWriteRecovered = "2027-01-01T00:00:02.000000+00:00"

func TestObservationWriterRetainsBusyFrontAndCommitsInOrder(t *testing.T) {
	f := newObservationWriteFixture(t)
	const cause = `{"kind":"observer_error"}`
	baseline := observationWriteTransition(t, f.run, 1, 1, observationWriteStart, "runner_degraded", cause)
	if _, inserted, err := broker.PersistTransition(f.conn, f.run.Owner(), baseline, broker.PersistenceLive); err != nil || !inserted {
		t.Fatalf("seed committed high-water mark: inserted=%t, %v", inserted, err)
	}
	writer := newObservationTestWriter(t, f)
	second := observationWriteTransition(t, f.run, 2, 2, observationWriteGap, "runner_degraded", cause)
	third := observationWriteTransition(t, f.run, 3, 3, observationWriteRecovered, "runner_degraded", cause)
	submitObservationWrite(t, writer, second, third)
	lock, err := f.reader.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if !f.reader.GetAutocommit() {
			if err := lock.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
	started := time.Now()
	if err := writer.Step(started.Add(90*time.Millisecond), observationWriteRecovered); err == nil {
		t.Fatal("write under an independent SQLite lock succeeded")
	}
	if elapsed := time.Since(started); elapsed > time.Second {
		t.Fatalf("blocked writer ignored its deadline: %s", elapsed)
	}
	if status := writer.Status(); status.PendingCount != 2 || status.Fenced {
		t.Fatalf("transient write changed queue ownership or size: %+v", status)
	}
	assertObservationWriteCounts(t, f, 1, 1, 0)
	if err := lock.Rollback(); err != nil {
		t.Fatal(err)
	}
	stepObservationWrite(t, writer, observationWriteRecovered)
	assertObservationWriteCounts(t, f, 2, 2, 0)
	assertObservationWriteOriginal(t, f, second)
	stepObservationWrite(t, writer, observationWriteRecovered)
	assertObservationWriteCounts(t, f, 3, 3, 0)
	assertObservationWriteOriginal(t, f, third)
	if status := writer.Status(); status.PendingCount != 0 || status.Fenced || status.Diagnostic != nil {
		t.Fatalf("drained writer retained transient state: %+v", status)
	}
}

func TestObservationWriterCoalescesGapAndKeepsRecoveryPairOrdered(t *testing.T) {
	f := newObservationWriteFixture(t)
	writer := newObservationTestWriter(t, f)
	first := observationWriteTransition(t, f.run, 1, 20, observationWriteStart, "runner_degraded", `{"kind":"observer_error"}`)
	submitObservationWrite(t, writer, first)
	if err := writer.RecordGap(ObservationParserFailure, observationWriteGap); err != nil {
		t.Fatal(err)
	}
	const secondFailure = "2027-01-01T00:00:01.500000+00:00"
	if err := writer.RecordGap(ObservationDetectorFailure, secondFailure); err != nil {
		t.Fatal(err)
	}
	if status := writer.Status(); status.GapCount != 2 || status.GapOpenSince == nil || *status.GapOpenSince != observationWriteGap {
		t.Fatalf("overlapping gaps did not preserve the first opening: %+v", status)
	}
	if err := writer.Resume(observationWriteRecovered, 22); err != nil {
		t.Fatal(err)
	}
	last := observationWriteTransition(t, f.run, 4, 23, observationWriteRecovered, "runner_degraded", `{"kind":"observer_error"}`)
	submitObservationWrite(t, writer, last)
	for range 4 {
		stepObservationWrite(t, writer, observationWriteRecovered)
	}
	assertObservationWriteCounts(t, f, 4, 4, 0)
	assertObservationWriteOriginal(t, f, first)
	assertObservationWriteOriginal(t, f, last)
	for _, tc := range []struct {
		seq             int64
		kind, at, ended string
	}{
		{2, "observer_error", observationWriteGap, "null"},
		{3, "storage_recovered", observationWriteRecovered, fmt.Sprintf("%q", observationWriteRecovered)},
	} {
		view := readObservationWriteEvent(t, f, tc.seq)
		want := fmt.Sprintf(`{"kind":%q,"gap_count":2,"gap_started_at":%q,"gap_ended_at":%s}`, tc.kind, observationWriteGap, tc.ended)
		if view.Event.Kind != "runner_degraded" || view.Event.ObservedAt != tc.at {
			t.Fatalf("gap event %d has wrong kind or observed time: %+v", tc.seq, view.Event)
		}
		assertObservationWriteCause(t, view.Event, want)
	}
	if status := writer.Status(); status.GapCount != 2 || status.GapOpenSince != nil || status.PendingCount != 0 {
		t.Fatalf("recovery did not close the coalesced interval: %+v", status)
	}
}

func TestObservationWriterPersistsRejectionAtSameSequence(t *testing.T) {
	f := newObservationWriteFixture(t)
	writer := newObservationTestWriter(t, f)
	observationWriteSQL(t, f.reader, `CREATE TRIGGER reject_original BEFORE INSERT ON member_runtime_events
		WHEN NEW.event_seq=1 AND NEW.kind='interaction_opened'
		BEGIN SELECT RAISE(ABORT,'fixture rejected opening'); END;`)
	opening := observationWriteTransition(t, f.run, 1, 30, observationWriteStart, "interaction_opened", "")
	episode, class := int64(1), broker.InteractionClass("permission_request")
	opening.EpisodeSeq, opening.Classification = &episode, &class
	next := observationWriteTransition(t, f.run, 2, 31, observationWriteGap, "runner_degraded", `{"kind":"observer_error"}`)
	submitObservationWrite(t, writer, opening, next)
	stepObservationWrite(t, writer, observationWriteRecovered)
	assertObservationWriteCounts(t, f, 1, 1, 0)
	rejected := readObservationWriteEvent(t, f, 1)
	var payload struct {
		Evidence struct {
			ScreenSeq uint64 `json:"screen_seq"`
		} `json:"evidence"`
		Cause struct {
			Kind       string `json:"kind"`
			Rejected   string `json:"rejected_kind"`
			ObservedAt string `json:"rejected_observed_at"`
			Error      string `json:"error"`
		} `json:"cause"`
	}
	if err := json.Unmarshal(rejected.Event.PayloadJSON, &payload); err != nil {
		t.Fatal(err)
	}
	if rejected.Event.Kind != "runner_degraded" || rejected.Event.ObservedAt != observationWriteRecovered || rejected.Interaction != nil ||
		payload.Evidence.ScreenSeq != 30 || payload.Cause.Kind != "event_rejected" || payload.Cause.Rejected != "interaction_opened" ||
		payload.Cause.ObservedAt != observationWriteStart || !strings.Contains(payload.Cause.Error, "fixture rejected opening") {
		t.Fatalf("failure was not replaced with the durable same-slot rejection: %+v", rejected)
	}
	stepObservationWrite(t, writer, observationWriteRecovered)
	assertObservationWriteCounts(t, f, 2, 2, 0)
	assertObservationWriteOriginal(t, f, next)
	if status := writer.Status(); status.GapCount != 0 || status.PendingCount != 0 || status.Fenced || status.Diagnostic != nil {
		t.Fatalf("successful rejection left an observation gap or fence: %+v", status)
	}
}

func TestObservationWriterFencesAllQueuedWorkAfterOwnerChange(t *testing.T) {
	f := newObservationWriteFixture(t)
	writer := newObservationTestWriter(t, f)
	const cause = `{"kind":"observer_error"}`
	first := observationWriteTransition(t, f.run, 1, 1, observationWriteStart, "runner_degraded", cause)
	second := observationWriteTransition(t, f.run, 2, 2, observationWriteGap, "runner_degraded", cause)
	submitObservationWrite(t, writer, first, second)
	observationWriteSQL(t, f.reader, `UPDATE member_runs SET owner_epoch=owner_epoch+1,owner_start_identity='new generation' WHERE run_id=31;`)
	_ = writer.Step(time.Now().Add(time.Second), observationWriteRecovered)
	if status := writer.Status(); !status.Fenced || status.PendingCount != 0 || status.GapCount != 2 || status.Diagnostic == nil {
		t.Fatalf("owner change did not fence and account for both entries: %+v", status)
	}
	third := observationWriteTransition(t, f.run, 3, 3, observationWriteRecovered, "runner_degraded", cause)
	if err := writer.Submit(third); err == nil {
		t.Fatal("fenced writer accepted a new event")
	}
	assertObservationWriteCounts(t, f, 0, 0, 0)
}

type observationWriteFixture struct {
	conn, reader *sqlite3.Conn
	run          broker.RunRecord
}

func newObservationWriteFixture(t *testing.T) observationWriteFixture {
	t.Helper()
	path := filepath.Join(t.TempDir(), "observation.db")
	if applied, err := storage.Prepare(path); err != nil || !applied {
		t.Fatalf("prepare fixture = (%t, %v)", applied, err)
	}
	conn := openObservationWriteDB(t, path)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	observationWriteSQL(t, conn, fmt.Sprintf(`
		INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'fixture',%[1]s);
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
		(11,1,'Director','active',%[1]s),(12,1,'Member','active',%[1]s);
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_runs(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,
		launch_nonce,runtime_path,resolved_mode,status,native_version,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
		VALUES(31,12,1,11,'codex',%[2]s,lower(hex(zeroblob(32))),%[3]s,'approve-for-me','running','0.177.3',2,'runner',1,'fixture-runner','incomplete');`,
		sqlite3.Quote(observationWriteStart), sqlite3.Quote(string(raw)), sqlite3.Quote(filepath.Join(filepath.Dir(path), "private-runtime"))))
	run, err := broker.GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	return observationWriteFixture{conn: conn, reader: openObservationWriteDB(t, path), run: run}
}

func openObservationWriteDB(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	return conn
}

func observationWriteSQL(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func newObservationTestWriter(t *testing.T, f observationWriteFixture) *ObservationWriter {
	t.Helper()
	writer, err := NewObservationWriter(f.conn, f.run)
	if err != nil {
		t.Fatal(err)
	}
	return writer
}

func observationWriteTransition(t *testing.T, run broker.RunRecord, sequence int64, screen uint64, at string, kind broker.RuntimeEventKind, cause string) broker.ObservedTransition {
	t.Helper()
	evidence, err := broker.RunEvidence(run, "fixture-rule", screen)
	if err != nil {
		t.Fatal(err)
	}
	value := broker.ObservedTransition{RunID: run.RunID, EventSeq: sequence, Kind: kind, ObservedAt: at, EvidenceJSON: evidence}
	if cause != "" {
		value.CauseJSON = json.RawMessage(cause)
	}
	return value
}

func submitObservationWrite(t *testing.T, writer *ObservationWriter, transitions ...broker.ObservedTransition) {
	t.Helper()
	for _, value := range transitions {
		if err := writer.Submit(value); err != nil {
			t.Fatalf("submit sequence %d: %v", value.EventSeq, err)
		}
	}
}

func stepObservationWrite(t *testing.T, writer *ObservationWriter, observedAt string) {
	t.Helper()
	if err := writer.Step(time.Now().Add(time.Second), observedAt); err != nil {
		t.Fatal(err)
	}
}

func observationWriteScalar(t *testing.T, conn *sqlite3.Conn, sql string) int64 {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if !stmt.Step() {
		t.Fatalf("no row for %s: %v", sql, stmt.Err())
	}
	value := stmt.ColumnInt64(0)
	if stmt.Step() || stmt.Err() != nil {
		t.Fatalf("expected one row for %s: %v", sql, stmt.Err())
	}
	return value
}

func assertObservationWriteCounts(t *testing.T, f observationWriteFixture, events, messages, episodes int64) {
	t.Helper()
	for _, tc := range []struct {
		table string
		want  int64
	}{
		{"member_runtime_events", events}, {"messages", messages}, {"member_interactions", episodes},
	} {
		if got := observationWriteScalar(t, f.reader, "SELECT count(*) FROM "+tc.table); got != tc.want {
			t.Fatalf("%s has %d rows, want %d", tc.table, got, tc.want)
		}
	}
}

func readObservationWriteEvent(t *testing.T, f observationWriteFixture, sequence int64) broker.RuntimeEventView {
	t.Helper()
	id := observationWriteScalar(t, f.reader, fmt.Sprintf("SELECT event_id FROM member_runtime_events WHERE run_id=%d AND event_seq=%d", f.run.RunID, sequence))
	view, err := broker.GetEvent(f.reader, id)
	if err != nil || view.Event.MessageID == nil || view.Event.EventSeq != sequence {
		t.Fatalf("read inbox event sequence %d = %+v, %v", sequence, view, err)
	}
	message, err := broker.GetMessage(f.reader, *view.Event.MessageID)
	if err != nil || message.FromMemberID != f.run.MemberID || message.ToMemberID != f.run.DirectorMemberID || message.Text != string(view.Event.PayloadJSON) {
		t.Fatalf("persisted inbox association disagrees with event %+v: %+v, %v", view.Event, message, err)
	}
	return view
}

func assertObservationWriteOriginal(t *testing.T, f observationWriteFixture, want broker.ObservedTransition) {
	t.Helper()
	view := readObservationWriteEvent(t, f, want.EventSeq)
	original, err := broker.OriginalTransition(view)
	if err != nil || original.EventSeq != want.EventSeq || original.Kind != want.Kind || original.ObservedAt != want.ObservedAt ||
		string(original.EvidenceJSON) != string(want.EvidenceJSON) {
		t.Fatalf("persisted transition = %+v, %v, want %+v", original, err, want)
	}
	assertObservationWriteCause(t, view.Event, string(want.CauseJSON))
}

func assertObservationWriteCause(t *testing.T, event broker.RuntimeEventRecord, want string) {
	t.Helper()
	var fields struct{ Cause json.RawMessage }
	if err := json.Unmarshal(event.PayloadJSON, &fields); err != nil {
		t.Fatal(err)
	}
	if string(fields.Cause) != want {
		t.Fatalf("event sequence %d cause = %s, want %s", event.EventSeq, fields.Cause, want)
	}
}
