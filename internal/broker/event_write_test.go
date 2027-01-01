package broker

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"reflect"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestPersistTransitionCommitsInteractionAndExactInboxFacts(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	reader := eventOpen(t, path)
	opening := eventWriteOpening(run, 1, 1)
	before := readEventViewDB(t, path)
	conn.CommitHook(func() bool { return false })
	_, inserted, err := PersistTransition(conn, run.Owner(), opening, PersistenceLive)
	conn.CommitHook(nil)
	if err == nil || inserted || !conn.GetAutocommit() {
		t.Fatalf("failed opening commit = (inserted %t, %v), autocommit %t", inserted, err, conn.GetAutocommit())
	}
	assertEventViewDBUnchanged(t, path, before)
	assertEventWriteCounts(t, reader, 0, 0, 0)

	opened := mustPersistEventWrite(t, conn, run.Owner(), opening, PersistenceLive)
	if opened.InteractionID == nil || opened.MessageID == nil || opened.ArchiveReason != nil || opened.NotificationState != "inbox" {
		t.Fatalf("invalid opening result: %+v", opened)
	}
	quote := func(value string) string {
		t.Helper()
		encoded, err := json.Marshal(value)
		if err != nil {
			t.Fatal(err)
		}
		return string(encoded)
	}
	want := fmt.Sprintf(`{"event_id":%d,"run_id":%d,"event_seq":1,"member_id":%d,"fleet_id":%d,"director_member_id":%d,"kind":"interaction_opened","interaction_id":%d,"classification":"permission_request","observed_at":%q,"source":"runner_screen","evidence":%s,"director_action":{"kind":"review_permission_request","instruction":"Verify the event and inspect the current request under the Director's approval policy.","inspect_argv":["cafleet","permission","inspect","%d","--event-id","%d","--from-member-id","%d","--json","--database-url",%s]}}`,
		opened.EventID, run.RunID, run.MemberID, run.FleetID, run.DirectorMemberID, *opened.InteractionID, eventTime, opening.EvidenceJSON,
		*opened.InteractionID, opened.EventID, run.DirectorMemberID, quote("sqlite:///"+path))
	assertEventWriteInbox(t, reader, run, opened, want)

	closed := opening
	closed.EventSeq, closed.Kind, closed.ObservedAt = 2, "interaction_closed", historyEventTime
	reason := InteractionCloseReason("not_visible")
	closed.CloseReason = &reason
	closed.EvidenceJSON = eventWriteEvidence("closing-frame", 121)
	eventExec(t, conn, `CREATE TEMP TRIGGER refuse_inbox BEFORE UPDATE OF text ON messages
		BEGIN SELECT RAISE(ABORT,'closure inbox failure'); END;`)
	before = readEventViewDB(t, path)
	_, inserted, err = PersistTransition(conn, run.Owner(), closed, PersistenceLive)
	eventExec(t, conn, `DROP TRIGGER refuse_inbox;`)
	if err == nil || inserted || !conn.GetAutocommit() {
		t.Fatalf("failed closure write = (inserted %t, %v), autocommit %t", inserted, err, conn.GetAutocommit())
	}
	assertEventViewDBUnchanged(t, path, before)
	assertEventWriteCounts(t, reader, 1, 1, 1)
	if view := readEventView(t, reader, opened.EventID); view.Interaction == nil || view.Interaction.ClosedAt != nil {
		t.Fatalf("failed closure changed the open episode: %+v", view.Interaction)
	}

	finished := mustPersistEventWrite(t, conn, run.Owner(), closed, PersistenceLive)
	view := readEventView(t, reader, finished.EventID)
	if !eventViewValue(finished.InteractionID, *opened.InteractionID) || view.Interaction == nil ||
		!eventViewValue(view.Interaction.CloseReason, reason) || !eventViewValue(view.Interaction.ClosedAt, historyEventTime) {
		t.Fatalf("closure did not close its opening episode: %+v", view)
	}
	assertEventViewJSON(t, view.Interaction.EvidenceJSON, opening.EvidenceJSON)
	var closurePayload struct {
		Evidence json.RawMessage `json:"evidence"`
	}
	if err := json.Unmarshal(finished.PayloadJSON, &closurePayload); err != nil {
		t.Fatal(err)
	}
	assertEventViewJSON(t, closurePayload.Evidence, closed.EvidenceJSON)
	assertEventWriteInbox(t, reader, run, finished, string(finished.PayloadJSON))
	assertEventWriteCounts(t, reader, 2, 2, 1)

	before = readEventViewDB(t, path)
	_, _, err = PersistTransition(conn, run.Owner(), eventWriteOpening(run, 3, 1), PersistenceLive)
	messageTestError(t, err, "invalid stored value for episode_seq: episode sequence is not increasing")
	assertEventViewDBUnchanged(t, path, before)
	next := mustPersistEventWrite(t, conn, run.Owner(), eventWriteOpening(run, 3, 3), PersistenceLive)
	if current := readEventView(t, reader, next.EventID).Interaction; current == nil || current.EpisodeSeq != 3 || current.ClosedAt != nil {
		t.Fatalf("new episode not stored: %+v", current)
	}
}

func TestPersistTransitionRejectsGapsAndConflictsButReturnsCommittedRetries(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	before := readEventViewDB(t, path)
	_, _, err := PersistTransition(conn, run.Owner(), eventWriteOpening(run, 2, 1), PersistenceLive)
	messageTestError(t, err, "invalid stored value for event_seq: event sequence is not the run's next value")
	assertEventViewDBUnchanged(t, path, before)
	transition := eventWriteOpening(run, 1, 1)
	first := mustPersistEventWrite(t, conn, run.Owner(), transition, PersistenceLive)
	before = readEventViewDB(t, path)
	assertEventWriteRetry(t, conn, run.Owner(), transition, PersistenceLive, first)
	transition.ObservedAt = historyEventTime
	_, _, err = PersistTransition(conn, run.Owner(), transition, PersistenceLive)
	messageTestError(t, err, "invalid stored value for event_seq: conflicting original transition")
	assertEventViewDBUnchanged(t, path, before)
	assertEventWriteCounts(t, conn, 1, 1, 1)
}

func TestPersistTransitionRecoveryFencesPriorOwnerAndArchivesAfterDeregistration(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	opening := eventWriteOpening(run, 1, 1)
	before := readEventViewDB(t, path)
	_, _, err := PersistTransition(conn, run.Owner(), opening, PersistenceRecovery)
	messageTestError(t, err, "invalid stored value for owner_kind: recovery requires reconciler ownership")
	assertEventViewDBUnchanged(t, path, before)
	first := mustPersistEventWrite(t, conn, run.Owner(), opening, PersistenceLive)
	closing := opening
	closing.EventSeq, closing.Kind, closing.ObservedAt = 2, "interaction_closed", historyEventTime
	reason := InteractionCloseReason("monitor_lost")
	closing.CloseReason = &reason
	before = readEventViewDB(t, path)
	_, _, err = PersistTransition(conn, run.Owner(), eventWriteLost(run, 2), PersistenceLive)
	messageTestError(t, err, "invalid stored value for kind: observer loss requires explicit recovery ownership")
	assertEventViewDBUnchanged(t, path, before)

	peer := eventOpen(t, path)
	eventExec(t, peer, `UPDATE members SET status='deregistered' WHERE member_id=12;
		UPDATE member_runs SET owner_epoch=3,owner_kind='reconciler',owner_pid=2,
		owner_start_identity='new-owner',status='recovering',recovery_origin_status='running' WHERE run_id=31;`)
	current := eventWriteRun(t, peer, run.RunID)
	before = readEventViewDB(t, path)
	_, _, err = PersistTransition(conn, run.Owner(), closing, PersistenceLive)
	messageTestError(t, err, "invalid stored value for member_runs.owner: stale ownership token")
	_, _, err = PersistTransition(conn, current.Owner(), closing, PersistenceLive)
	messageTestError(t, err, "invalid stored value for notification_state: live notification requires active runner ownership")
	assertEventWriteRetry(t, conn, current.Owner(), opening, PersistenceRecovery, first)
	assertEventViewDBUnchanged(t, path, before)

	archived := mustPersistEventWrite(t, conn, current.Owner(), closing, PersistenceRecovery)
	if archived.NotificationState != "archived" || archived.MessageID != nil || !eventViewValue(archived.ArchiveReason, ArchiveReason("member_inactive")) {
		t.Fatalf("recovery closure has invalid destination: %+v", archived)
	}
	view := readEventView(t, peer, archived.EventID)
	if !reflect.DeepEqual(view.Event, archived) || view.Interaction == nil || !eventViewValue(view.Interaction.CloseReason, reason) {
		t.Fatalf("recovery closure did not durably close the episode: %+v", view)
	}
	assertEventWriteCounts(t, peer, 2, 1, 1)
	assertEventWriteRetry(t, conn, current.Owner(), closing, PersistenceRecovery, archived)
}

func TestPersistTransitionNativeExitRetainsRetryButClosesLiveSequence(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	transition := ObservedTransition{
		RunID: run.RunID, EventSeq: 1, Kind: "runner_exited", ObservedAt: eventTime,
		EvidenceJSON: eventWriteEvidence("native-exit", 120),
		CauseJSON:    json.RawMessage(`{"kind":"native_exit","exit_code":7,"exit_signal":null}`),
	}
	first := mustPersistEventWrite(t, conn, run.Owner(), transition, PersistenceLive)
	exited := eventWriteRun(t, eventOpen(t, path), run.RunID)
	if exited.Status != "exited" || !eventViewValue(exited.EndedAt, eventTime) || !eventViewValue(exited.ExitCode, int64(7)) {
		t.Fatalf("native exit did not settle the run: %+v", exited)
	}
	before := readEventViewDB(t, path)
	assertEventWriteRetry(t, conn, run.Owner(), transition, PersistenceLive, first)
	_, _, err := PersistTransition(conn, run.Owner(), eventWriteOpening(run, 2, 1), PersistenceLive)
	messageTestError(t, err, "invalid stored value for member_runs.status: terminal runs accept only committed retries or owned recovery")
	assertEventViewDBUnchanged(t, path, before)
}

func TestPersistTransitionInTransactionLeavesSettlementToCaller(t *testing.T) {
	conn, path, run := eventWriteFixture(t)
	reader := eventOpen(t, path)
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
	bound := eventWriteRun(t, conn, run.RunID)
	transition := eventWriteOpening(run, 1, 1)
	event, inserted, err := PersistTransitionInTransaction(conn, bound, transition, PersistenceLive)
	if err != nil || !inserted || conn.GetAutocommit() || event.MessageID == nil {
		t.Fatalf("nested write = (%+v, %t, %v), autocommit %t", event, inserted, err, conn.GetAutocommit())
	}
	assertEventWriteCounts(t, conn, 1, 1, 1)
	assertEventWriteCounts(t, reader, 0, 0, 0)
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	assertEventWriteCounts(t, reader, 0, 0, 0)
	mustPersistEventWrite(t, conn, run.Owner(), transition, PersistenceLive)
	assertEventWriteCounts(t, reader, 1, 1, 1)
}

func eventWriteFixture(t *testing.T) (*sqlite3.Conn, string, RunRecord) {
	t.Helper()
	conn, path := eventFixture(t)
	eventExec(t, conn, `DELETE FROM member_runtime_events; DELETE FROM messages; DELETE FROM member_interactions;`)
	return conn, path, eventWriteRun(t, conn, 31)
}

func eventWriteRun(t *testing.T, conn *sqlite3.Conn, id int64) RunRecord {
	t.Helper()
	run, err := GetRun(conn, id)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

func eventWriteEvidence(rule string, screen int) json.RawMessage {
	metadata := fmt.Sprintf(`{"backend":"codex","native_version":"0.177.3","rule_id":%q,"screen_seq":%d}`, rule, screen)
	return fmt.Appendf(nil, `%s,"evidence_digest":"%x"}`, metadata[:len(metadata)-1], sha256.Sum256([]byte(metadata)))
}

func eventWriteOpening(run RunRecord, sequence, episode int64) ObservedTransition {
	class := InteractionClass("permission_request")
	return ObservedTransition{
		RunID: run.RunID, EventSeq: sequence, EpisodeSeq: &episode, Classification: &class,
		Kind: "interaction_opened", ObservedAt: eventTime, EvidenceJSON: eventWriteEvidence("codex-exec-approval", 120),
	}
}

func eventWriteLost(run RunRecord, sequence int64) ObservedTransition {
	return ObservedTransition{
		RunID: run.RunID, EventSeq: sequence, Kind: "runner_lost", ObservedAt: historyEventTime,
		EvidenceJSON: eventWriteEvidence("monitor-lost", 121), CauseJSON: json.RawMessage(`{"kind":"monitor_lost"}`),
	}
}

func mustPersistEventWrite(t *testing.T, conn *sqlite3.Conn, owner RunOwner, transition ObservedTransition, mode PersistenceMode) RuntimeEventRecord {
	t.Helper()
	event, inserted, err := PersistTransition(conn, owner, transition, mode)
	if err != nil || !inserted {
		t.Fatalf("persist %s (%s) = (%+v, inserted %t, %v)", transition.Kind, mode, event, inserted, err)
	}
	return event
}

func assertEventWriteRetry(t *testing.T, conn *sqlite3.Conn, owner RunOwner, transition ObservedTransition, mode PersistenceMode, want RuntimeEventRecord) {
	t.Helper()
	event, inserted, err := PersistTransition(conn, owner, transition, mode)
	if err != nil || inserted || !reflect.DeepEqual(event, want) {
		t.Fatalf("retry = (%+v, inserted %t, %v), want existing event %+v", event, inserted, err, want)
	}
}

func assertEventWriteInbox(t *testing.T, conn *sqlite3.Conn, run RunRecord, event RuntimeEventRecord, want string) {
	t.Helper()
	if event.MessageID == nil {
		t.Fatal("inbox event has no message")
	}
	message, err := GetMessage(conn, *event.MessageID)
	if err != nil || message.Text != want || string(event.PayloadJSON) != want ||
		message.FromMemberID != run.MemberID || message.ToMemberID != run.DirectorMemberID || message.StatusState != "queued" {
		t.Fatalf("event payload %s and inbox message %+v, error %v; want queued message %s", event.PayloadJSON, message, err, want)
	}
}

func assertEventWriteCounts(t *testing.T, conn *sqlite3.Conn, events, messages, interactions int64) {
	t.Helper()
	for _, tc := range []struct {
		table string
		want  int64
	}{
		{"member_runtime_events", events}, {"messages", messages}, {"member_interactions", interactions},
	} {
		if got := messageTestCount(t, conn, "SELECT count(*) FROM "+tc.table); got != tc.want {
			t.Fatalf("persisted %s rows = %d, want %d", tc.table, got, tc.want)
		}
	}
}
