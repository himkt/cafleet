package broker

import (
	"reflect"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

func TestGetMemberAndActiveMemberLoadPlacementAndLatestRuntime(t *testing.T) {
	conn := memberRegistry(t)
	eventExec(t, conn, "UPDATE member_runs SET status='exited' WHERE run_id=31")
	addRun(t, conn, 43, 12, "running")
	got, err := GetMember(conn, 12, 1)
	if err != nil || got == nil {
		t.Fatalf("GetMember = %+v, %v; want the active Worker", got, err)
	}
	if got.MemberID != 12 || got.FleetID != 1 || got.Kind != "member" || got.Name != "Member" ||
		got.Description != "worker description" || got.RegisteredAt != eventTime {
		t.Fatalf("member record = %+v; want worker identity and profile", got)
	}
	p := got.Placement
	if p.Backend != "tmux" || p.MuxSession != "fleet" || p.WindowOrdinal != 2 || p.ColumnSide != "right" ||
		p.CodingAgent != "codex" || p.CreatedAt != eventTime || p.MuxServer != "/fixture/tmux.sock" {
		t.Fatalf("worker placement = %+v; want recorded tmux placement", p)
	}
	assertRunValue(t, "window ID", p.MuxWindowID, "@2")
	assertRunValue(t, "window name", p.MuxWindowName, "worker")
	assertRunValue(t, "pane ID", p.MuxPaneID, "%2")
	if got.Runtime == nil || got.Runtime.Run.RunID != 43 {
		t.Fatalf("member runtime = %+v; want latest run 43", got.Runtime)
	}
	active, err := ActiveMember(conn, 12)
	if err != nil || !reflect.DeepEqual(active, *got) {
		t.Fatalf("ActiveMember = %+v, %v; want the same member as GetMember", active, err)
	}
	root, err := GetMember(conn, 11, 1)
	if err != nil || root == nil || root.Kind != "director" || root.Runtime != nil {
		t.Fatalf("root member = %+v, %v; want a Director without a member run", root, err)
	}
}

func TestGetMemberAndActiveMemberEnforceMembership(t *testing.T) {
	conn := memberRegistry(t)
	if got, err := GetMember(conn, 12, 2); err != nil || got != nil {
		t.Fatalf("out-of-fleet member = %+v, %v; want no match", got, err)
	}
	if got, err := GetMember(conn, 14, 1); err != nil || got != nil {
		t.Fatalf("member without a placement = %+v, %v; want no match", got, err)
	}
	eventExec(t, conn, "UPDATE members SET status='deregistered' WHERE member_id=12")
	if got, err := GetMember(conn, 12, 1); err != nil || got != nil {
		t.Fatalf("deregistered member = %+v, %v; want no match", got, err)
	}
	_, err := ActiveMember(conn, 12)
	fleetCheckError(t, err, "Member 12 not found")
	eventExec(t, conn, "UPDATE members SET status='corrupt' WHERE member_id=12")
	_, err = ActiveMember(conn, 12)
	fleetCheckError(t, err, "invalid stored value for members.status: corrupt")
	eventExec(t, conn, "UPDATE fleets SET deleted_at=created_at WHERE fleet_id=1")
	_, err = GetMember(conn, 99, 1)
	fleetCheckError(t, err, "fleet 1 is deleted")
}

func TestListMembersOrdersActivePlacedRowsWithoutReadingRuntime(t *testing.T) {
	conn := memberRegistry(t)
	eventExec(t, conn, "UPDATE member_runs SET database_identity_json='{}' WHERE run_id=31")
	if _, err := GetMember(conn, 12, 1); err == nil {
		t.Fatal("member detail accepted corrupt runtime data")
	}
	rows, err := ListMembers(conn, 1)
	if err != nil || len(rows) != 3 || rows[0].MemberID != 11 || rows[1].MemberID != 12 || rows[2].MemberID != 13 {
		t.Fatalf("ListMembers = %+v, %v; want members 11, 12 and 13 in that order", rows, err)
	}
	for _, row := range rows {
		if row.Runtime != nil {
			t.Fatalf("list loaded runtime for member %d", row.MemberID)
		}
	}
	pending := rows[2].Placement
	if pending.MuxWindowID != nil || pending.MuxWindowName != nil || pending.MuxPaneID != nil || pending.WindowOrdinal != 3 {
		t.Fatalf("pending placement = %+v; want ordinal 3 with nullable pane and window", pending)
	}
}

func TestReadPlacementSupportsAnOffsetAndRejectsInvalidStoredValues(t *testing.T) {
	conn := memberRegistry(t)
	p, err := memberReadOffsetPlacement(t, conn)
	if err != nil || p.Backend != "tmux" || p.ColumnSide != "right" || p.CreatedAt != eventTime {
		t.Fatalf("ReadPlacement with prefixed columns = %+v, %v; want worker placement", p, err)
	}
	assertRunValue(t, "pane ID", p.MuxPaneID, "%2")
	for _, tc := range []struct{ name, change, want string }{
		{"unregistered backend", "backend='unknown'", "invalid stored value for member_placements.backend: unknown"},
		{"unregistered coding agent", "coding_agent='unknown'", "invalid stored value for member_placements.coding_agent: unknown"},
		{"partially populated pane", "mux_window_name=NULL", "invalid stored value for member_placements.pane: unexpected SQLite value"},
		{"nontext multiplexer session", "mux_session=x'666c656574'", "invalid stored value for member_placements.mux_session: unexpected SQLite value"},
		{"invalid UTF-8 server", "mux_server=CAST(x'ff' AS TEXT)", "invalid stored value for member_placements.mux_server: not valid UTF-8"},
		{"invalid column side", "column_side='center'", "invalid stored value for member_placements.column_side: center"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := memberRegistry(t)
			eventExec(t, fixture, "PRAGMA ignore_check_constraints=ON; UPDATE member_placements SET "+tc.change+" WHERE member_id=12; PRAGMA ignore_check_constraints=OFF")
			_, err := memberReadOffsetPlacement(t, fixture)
			fleetCheckError(t, err, tc.want)
			_, err = GetMember(fixture, 12, 1)
			fleetCheckError(t, err, tc.want)
		})
	}
}

func TestMemberActivitiesUseStoredMessageStampsAndUTCIdle(t *testing.T) {
	conn := memberRegistry(t)
	const lastFromWorker = "2026-10-26T10:00:16.250000+00:00"
	const lastFromDirector = "2026-10-26T05:00:18.100000−05:00"
	eventExec(t, conn, `
		UPDATE messages SET created_at='2026-10-26T10:00:10Z' WHERE message_id=61;
		UPDATE messages SET created_at=`+sqlite3.Quote(lastFromWorker)+` WHERE message_id=62;
		UPDATE member_runs SET database_identity_json='{}' WHERE run_id=31;
		INSERT INTO messages(message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
		VALUES (63,11,12,`+sqlite3.Quote(lastFromDirector)+`,'queued','2026-10-26T11:00:00Z','pending message');`)
	now := time.Date(2026, 10, 26, 10, 0, 20, 900_000_000, time.UTC)
	rows, err := MemberActivities(conn, 1, now)
	if err != nil || len(rows) != 3 || rows[0].Member.MemberID != 11 || rows[1].Member.MemberID != 12 || rows[2].Member.MemberID != 13 {
		t.Fatalf("MemberActivities = %+v, %v; want members ordered by ID", rows, err)
	}
	assertRunValue(t, "director last sent", rows[0].LastSent, lastFromDirector)
	assertRunValue(t, "director last received", rows[0].LastRecv, lastFromWorker)
	assertRunValue(t, "director idle seconds", rows[0].Idle, int64(2))
	assertRunValue(t, "worker last sent", rows[1].LastSent, lastFromWorker)
	assertRunValue(t, "worker last received", rows[1].LastRecv, lastFromDirector)
	assertRunValue(t, "worker idle seconds", rows[1].Idle, int64(2))
	if rows[1].Member.Runtime != nil || rows[2].LastSent != nil || rows[2].LastRecv != nil || rows[2].Idle != nil {
		t.Fatalf("activity populated absent values: %+v", rows)
	}
	eventExec(t, conn, "UPDATE messages SET created_at='2026-10-26T10:01:00Z' WHERE message_id=63")
	rows, err = MemberActivities(conn, 1, now)
	if err != nil || len(rows) != 3 {
		t.Fatalf("MemberActivities with a future stamp = %+v, %v", rows, err)
	}
	assertRunValue(t, "idle for future activity", rows[1].Idle, int64(0))
	eventExec(t, conn, "UPDATE messages SET created_at='bad timestamp' WHERE message_id=63")
	_, err = MemberActivities(conn, 1, now)
	fleetCheckError(t, err, "invalid stored value for messages.created_at: bad timestamp")
}

func memberReadOffsetPlacement(t *testing.T, conn *sqlite3.Conn) (Placement, error) {
	t.Helper()
	stmt, _, err := conn.Prepare("SELECT 'prefix', 99, " + PlacementColumns +
		" FROM members m JOIN member_placements p ON p.member_id=m.member_id WHERE m.member_id=12")
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if !stmt.Step() {
		t.Fatalf("placement fixture did not return a row: %v", stmt.Err())
	}
	return ReadPlacement(stmt, 2)
}

func memberRegistry(t *testing.T) *sqlite3.Conn {
	t.Helper()
	conn, _ := eventFixture(t)
	eventExec(t, conn, `
		INSERT INTO fleets(fleet_id,name,created_at) VALUES(2,'Other Fleet','fixture');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
			(14,1,'No placement','active','fixture'), (15,1,'Inactive','deregistered','fixture'),
			(21,2,'Other Director','active','fixture');
		UPDATE fleets SET director_member_id=21 WHERE fleet_id=2;
		UPDATE members SET description='worker description' WHERE member_id=12;
		INSERT INTO member_placements(member_id,backend,mux_session,mux_window_id,mux_window_name,
			window_ordinal,column_side,mux_pane_id,coding_agent,mux_server) VALUES
			(13,'tmux','fleet',NULL,NULL,3,'left',NULL,'opencode','/fixture/tmux.sock'),
			(12,'tmux','fleet','@2','worker',2,'right','%2','codex','/fixture/tmux.sock'),
			(11,'tmux','fleet','@1','root',0,'left','%1','claude','/fixture/tmux.sock'),
			(15,'tmux','fleet',NULL,NULL,4,'left',NULL,'codex','/fixture/tmux.sock'),
			(21,'herdr','other','1','other',0,'left','1','codex','fixture-server');`)
	return conn
}
