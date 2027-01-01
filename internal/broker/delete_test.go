package broker

import (
	"fmt"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

const deletePreviewReservedAt = "2026-10-26T10:01:00.000000+00:00"
const deletePreviewAttemptedAt = "2026-10-26T10:02:00.000000+00:00"

func TestRetirePreviewUsesOnlyMatchingAttemptEvidence(t *testing.T) {
	for _, test := range []struct {
		name    string
		attempt *PreviewAttempt
		stamp   string
	}{
		{"no attempt", nil, deletePreviewReservedAt},
		{"matching attempt", &PreviewAttempt{Recipient: 11, MessageID: 62, ReservedAt: deletePreviewReservedAt, AttemptedAt: deletePreviewAttemptedAt}, deletePreviewAttemptedAt},
		{"other recipient", &PreviewAttempt{Recipient: 12, MessageID: 62, ReservedAt: deletePreviewReservedAt, AttemptedAt: deletePreviewAttemptedAt}, deletePreviewReservedAt},
		{"other message", &PreviewAttempt{Recipient: 11, MessageID: 61, ReservedAt: deletePreviewReservedAt, AttemptedAt: deletePreviewAttemptedAt}, deletePreviewReservedAt},
		{"older reservation", &PreviewAttempt{Recipient: 11, MessageID: 62, ReservedAt: eventTime, AttemptedAt: deletePreviewAttemptedAt}, deletePreviewReservedAt},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, path := deleteRowsFixture(t)
			other := readDeleteMessage(t, conn, 61)
			member := readDeleteMessage(t, conn, 63)
			before := readDeleteMessage(t, conn, 62)
			peer := eventOpen(t, path)
			tx := beginDeleteRows(t, conn)
			retired, err := RetirePreview(conn, 11, test.attempt)
			if err != nil || !eventViewValue(retired, 62) || conn.GetAutocommit() {
				t.Fatalf("retired reservation = %v, %v; want message 62 inside the caller transaction", retired, err)
			}
			assertDeleteMessage(t, peer, before)
			if again, err := RetirePreview(conn, 11, test.attempt); err != nil || again != nil {
				t.Fatalf("retiring twice = %v, %v; want no remaining reservation", again, err)
			}
			if err := tx.Commit(); err != nil {
				t.Fatal(err)
			}
			before.StatusState, before.StatusTimestamp = "uncertain", test.stamp
			assertDeleteMessage(t, peer, before)
			assertDeleteMessage(t, peer, other)
			assertDeleteMessage(t, peer, member)
			assertDeleteCount(t, peer, `SELECT count(*) FROM messages WHERE message_id=62 AND preview_reserved_at IS NULL`, 1)
			assertDeleteCount(t, peer, `SELECT count(*) FROM messages WHERE message_id=63 AND preview_reserved_at IS NOT NULL`, 1)
		})
	}
}

func TestDeleteFleetRowsDetachesOnlyItsDirectorAndRetainsHistory(t *testing.T) {
	conn, path := deleteRowsFixture(t)
	peer := eventOpen(t, path)
	ordinary := readDeleteMessage(t, peer, 61)
	member := readDeleteMessage(t, peer, 63)
	foreign := readDeleteMessage(t, peer, 64)
	retired := readDeleteMessage(t, peer, 62)
	run, err := GetRun(peer, 31)
	if err != nil {
		t.Fatal(err)
	}
	opening := eventAssertBound(t, peer)

	tx := beginDeleteRows(t, conn)
	count, id, err := DeleteFleetRows(conn, 1)
	if err != nil || count != 2 || !eventViewValue(id, 62) || conn.GetAutocommit() {
		t.Fatalf("delete fleet = %d, %v, %v; want two active members and reservation 62 within the transaction", count, id, err)
	}
	assertDeleteCount(t, peer, `SELECT count(*) FROM fleets WHERE fleet_id=1 AND deleted_at IS NULL`, 1)
	assertDeleteCount(t, peer, `SELECT count(*) FROM director_sessions WHERE fleet_id=1`, 1)
	assertDeleteMessage(t, peer, retired)
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	fleet, err := RequireFleet(peer, 1)
	if err != nil || fleet.DeletedAt == nil || fleet.DirectorMemberID != 11 {
		t.Fatalf("deleted fleet history = %+v, %v", fleet, err)
	}
	if _, err := time.Parse(time.RFC3339Nano, *fleet.DeletedAt); err != nil {
		t.Fatalf("invalid deletion timestamp: %v", err)
	}
	assertDeleteCount(t, peer, `SELECT count(*) FROM members WHERE fleet_id=1 AND status='deregistered'`, 3)
	assertDeleteCount(t, peer, `SELECT count(*) FROM member_placements WHERE member_id IN (11,12,13)`, 0)
	assertDeleteCount(t, peer, `SELECT count(*) FROM member_placements WHERE member_id=21`, 1)
	assertDeleteCount(t, peer, `SELECT count(*) FROM members WHERE member_id=21 AND status='active'`, 1)
	assertDeleteCount(t, peer, `SELECT count(*) FROM director_sessions WHERE session_id='fixture-director'
		AND fleet_id IS NULL AND observed_at IS NULL AND rows IS NULL AND columns IS NULL
		AND min_rows IS NULL AND min_columns IS NULL AND delivery_state IS NULL AND reason IS NULL
		AND message_id IS NULL AND last_uncertain_at IS NULL AND last_uncertain_message_id IS NULL
		AND native_pid=211 AND native_started_at='native-start' AND mux_pane_id='%11'`, 1)
	assertDeleteCount(t, peer, `SELECT count(*) FROM director_sessions WHERE session_id='foreign-director'
		AND fleet_id=2 AND observed_at='foreign-observation' AND rows=32 AND columns=110
		AND reason='ready' AND message_id=64 AND last_uncertain_message_id=65`, 1)

	retired.StatusState, retired.StatusTimestamp = "uncertain", deletePreviewReservedAt
	assertDeleteMessage(t, peer, retired)
	assertDeleteMessage(t, peer, ordinary)
	assertDeleteMessage(t, peer, member)
	assertDeleteMessage(t, peer, foreign)
	assertDeleteCount(t, peer, `SELECT count(*) FROM messages WHERE message_id=62 AND preview_reserved_at IS NULL`, 1)
	assertDeleteCount(t, peer, `SELECT count(*) FROM messages WHERE message_id IN (63,64) AND preview_reserved_at IS NOT NULL`, 2)
	if got, err := GetRun(peer, 31); err != nil || !reflect.DeepEqual(got, run) {
		t.Fatalf("fleet deletion changed its run history: %+v, %v", got, err)
	}
	if got := eventAssertBound(t, peer); got != opening {
		t.Fatalf("fleet deletion changed linked event history")
	}

	tx = beginDeleteRows(t, conn)
	if count, id, err := DeleteFleetRows(conn, 1); err != nil || count != 0 || id != nil {
		t.Fatalf("repeat deletion = %d, %v, %v; want an empty success", count, id, err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	if after, err := RequireFleet(peer, 1); err != nil || !reflect.DeepEqual(after, fleet) {
		t.Fatalf("deletion retry changed fleet timestamp or identity: %+v, %v", after, err)
	}
}

func TestDeleteFleetRowsSkipsReservationWithoutBoundDirectorSession(t *testing.T) {
	conn, path := deleteRowsFixture(t)
	eventExec(t, conn, `DELETE FROM director_sessions WHERE fleet_id=1;`)
	before := readDeleteMessage(t, conn, 62)
	tx := beginDeleteRows(t, conn)
	if count, retired, err := DeleteFleetRows(conn, 1); err != nil || count != 2 || retired != nil {
		t.Fatalf("unbound fleet deletion = %d, %v, %v; want two deregistrations and no retirement", count, retired, err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	peer := eventOpen(t, path)
	assertDeleteMessage(t, peer, before)
	assertDeleteCount(t, peer, `SELECT count(*) FROM messages WHERE message_id=62 AND preview_reserved_at IS NOT NULL`, 1)
}

func TestDeleteFleetRowsLeavesPartialEffectsToCallerRollback(t *testing.T) {
	conn, path := deleteRowsFixture(t)
	peer := eventOpen(t, path)
	before := readEventViewDB(t, path)
	tx := beginDeleteRows(t, conn)
	_, _, err := DeleteFleetRows(conn, 99)
	messageTestError(t, err, "fleet '99' not found.")
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	assertEventViewDBUnchanged(t, path, before)

	eventExec(t, conn, `CREATE TEMP TRIGGER refuse_fleet_placement_delete BEFORE DELETE ON member_placements
		WHEN OLD.member_id=12 BEGIN SELECT RAISE(ABORT,'placement delete refused'); END;`)
	tx = beginDeleteRows(t, conn)
	_, _, err = DeleteFleetRows(conn, 1)
	if err == nil || !strings.Contains(err.Error(), "placement delete refused") || conn.GetAutocommit() {
		t.Fatalf("delete with a late failure: %v, autocommit=%t", err, conn.GetAutocommit())
	}
	assertDeleteCount(t, peer, `SELECT count(*) FROM director_sessions WHERE fleet_id=1`, 1)
	assertDeleteCount(t, peer, `SELECT count(*) FROM messages WHERE message_id=62 AND status_state='queued' AND preview_reserved_at IS NOT NULL`, 1)
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	assertEventViewDBUnchanged(t, path, before)
	eventExec(t, conn, `DROP TRIGGER refuse_fleet_placement_delete;`)
	tx = beginDeleteRows(t, conn)
	if count, id, err := DeleteFleetRows(conn, 1); err != nil || count != 2 || !eventViewValue(id, 62) {
		t.Fatalf("retry deletion = %d, %v, %v", count, id, err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
}

func deleteRowsFixture(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	conn, path := eventFixture(t)
	eventExec(t, conn, fmt.Sprintf(`
		INSERT INTO fleets(fleet_id,name,created_at) VALUES(2,'Foreign fleet',%[1]s);
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES(21,2,'Foreign Director','active',%[1]s);
		UPDATE fleets SET director_member_id=21 WHERE fleet_id=2;
		UPDATE members SET status='deregistered' WHERE member_id=13;
		INSERT INTO member_placements(member_id,mux_session,window_ordinal,column_side,backend,mux_server,coding_agent)
		SELECT member_id,'test-session',0,'left','tmux','/private/fixture','codex' FROM members;
		UPDATE messages SET preview_reserved_at=%[2]s WHERE message_id=62;
		INSERT INTO messages(message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text,preview_reserved_at)
		VALUES (63,11,12,%[1]s,'queued',%[1]s,'ordinary reservation',%[2]s),
			(64,21,21,%[1]s,'queued',%[1]s,'foreign reservation',%[2]s),
			(65,21,21,%[1]s,'uncertain',%[1]s,'foreign uncertainty',NULL),
			(66,11,11,%[1]s,'uncertain',%[1]s,'prior uncertainty',NULL);
		INSERT INTO director_sessions(session_id,runner_pid,runner_started_at,executable_identity,native_pid,native_started_at,database_identity,
			coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id,fleet_id,observed_at,rows,columns,min_rows,min_columns,
			delivery_state,reason,message_id,last_uncertain_at,last_uncertain_message_id)
		VALUES ('fixture-director',111,'runner-start','exe',211,'native-start','{}','codex','tmux','/private/fixture','test-session','@1','%%11',
			1,%[1]s,24,80,20,60,'held','pane_busy',62,%[1]s,66),
			('foreign-director',121,'foreign-start','exe',221,'foreign-native','{}','codex','tmux','/private/fixture','test-session','@2','%%21',
			2,'foreign-observation',32,110,20,60,'ready','ready',64,%[1]s,65);`, sqlite3.Quote(eventTime), sqlite3.Quote(deletePreviewReservedAt)))
	return conn, path
}

func beginDeleteRows(t *testing.T, conn *sqlite3.Conn) sqlite3.Txn {
	t.Helper()
	tx, err := conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
	return tx
}

func readDeleteMessage(t *testing.T, conn *sqlite3.Conn, id int64) Message {
	t.Helper()
	message, err := GetMessage(conn, id)
	if err != nil {
		t.Fatal(err)
	}
	return message
}

func assertDeleteMessage(t *testing.T, conn *sqlite3.Conn, want Message) {
	t.Helper()
	if got := readDeleteMessage(t, conn, want.MessageID); got != want {
		t.Fatalf("message %d = %+v; want %+v", want.MessageID, got, want)
	}
}

func assertDeleteCount(t *testing.T, conn *sqlite3.Conn, sql string, want int64) {
	t.Helper()
	if got := messageTestCount(t, conn, sql); got != want {
		t.Fatalf("%s = %d; want %d", sql, got, want)
	}
}
