//go:build darwin || linux

package lifecycle

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const deleteTestStamp = "2026-01-01T00:00:00Z"

func TestMultiplexerDeletionHostFencesServerAndLivePaneBeforeClosing(t *testing.T) {
	for _, tc := range []struct{ name, placementServer, context, detail string }{
		{"different server", "other", "", "belongs to a different registered multiplexer server"},
		{"moved pane", "fixture", "main|@2|%12\n", "has changed placement"},
		{"matching pane then moved survivor", "fixture", "main|@1|%12\n", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			window, pane := "@1", "%12"
			placement := broker.Placement{Backend: "tmux", MuxServer: tc.placementServer, MuxSession: "main", MuxWindowID: &window, MuxPaneID: &pane}
			var steps []deleteTestMuxStep
			if tc.context != "" {
				steps = append(steps, deleteTestMuxStep{[]string{"display-message", "-p", "-t", "%12", "#{session_name}|#{window_id}|#{pane_id}"}, tc.context})
			}
			if tc.detail == "" {
				steps = append(steps, deleteTestMuxStep{[]string{"kill-pane", "-t", "%12"}, ""},
					deleteTestMuxStep{[]string{"display-message", "-p", "-t", "%11", "#{session_name}|#{window_id}|#{pane_id}"}, "elsewhere|@1|%11\n"})
			}
			runner := &deleteTestMuxRunner{t: t, steps: steps}
			h := NewMultiplexerDeletionHost(mux.CallerServer{Backend: "tmux", Name: "fixture"}, runner)
			err := h.ClosePane(placement, time.Now().Add(5*time.Second))
			deleteTestError(t, err, tc.detail)
			if err == nil {
				director := "%11"
				deleteTestError(t, h.RestoreLayout([]string{director}, &director), "changed placement")
			}
			if len(runner.steps) != 0 {
				t.Fatalf("missing native command %q", runner.steps[0].args)
			}
		})
	}
}

func TestEndMemberFencesCleanupAndPostCloseDeregistration(t *testing.T) {
	for _, tc := range []struct {
		name, detail string
		calls        []string
		deleted      bool
	}{
		{"stale placement", "member placement or runtime ownership changed before cleanup", nil, false},
		{"shutdown unconfirmed", "child cleanup remains unconfirmed: fixture cleanup failed", []string{"shutdown"}, false},
		{"recovery incomplete", "member recovery remains incomplete", []string{"shutdown", "recover"}, false},
		{"foreign recovery proof", "recovery completion does not match the pinned deletion target", []string{"shutdown", "recover"}, false},
		{"scope changed during recovery", "scope rejected newly placed pane", []string{"shutdown", "recover"}, false},
		{"replacement after close", "pane %12 was closed, but deregister failed: member placement or runtime ownership changed after pane close", []string{"shutdown", "recover", "close:%12"}, false},
		{"registry rejects deregistration after close", "pane %12 was closed, but deregister failed:", []string{"shutdown", "recover", "close:%12"}, false},
		{"restore fails after commit", "", []string{"shutdown", "recover", "close:%12", "restore"}, true},
		{"dead owner skips shutdown", "", []string{"recover", "close:%12", "restore"}, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newDeleteTestFixture(t, 1)
			f.seedRun(t, tc.name != "dead owner skips shutdown")
			snapshot := deleteTestActiveMember(t, f.conn, 12)
			held, layout := f.hold(t, snapshot.Placement)
			h := f.newHost(t)
			scope := func(*sqlite3.Conn) error { return nil }
			switch tc.name {
			case "stale placement":
				deleteTestSQL(t, f.reader, "UPDATE member_placements SET mux_session='other' WHERE member_id=12")
			case "shutdown unconfirmed":
				h.shutdown = NewShutdownOutcome(nil, []string{"fixture cleanup failed"})
			case "recovery incomplete":
				h.outcome = Recovering
			case "foreign recovery proof":
				h.badProof = true
			case "scope changed during recovery":
				h.afterRecovery = func() {
					deleteTestSQL(t, f.reader, "UPDATE member_placements SET mux_pane_id='%99',mux_window_id='@1',mux_window_name='main' WHERE member_id=19")
				}
				scope = func(conn *sqlite3.Conn) error {
					if deleteTestText(t, conn, "SELECT count(*) FROM member_placements WHERE member_id=19 AND mux_pane_id IS NULL") != "1" {
						return errors.New("scope rejected newly placed pane")
					}
					return nil
				}
			case "replacement after close":
				h.onClose = func(string) error {
					deleteTestSQL(t, f.reader, `INSERT INTO member_runs (run_id,member_id,fleet_id,director_member_id,backend,
						database_identity_json,launch_nonce,runtime_path,resolved_mode,status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
						SELECT 22,member_id,fleet_id,director_member_id,backend,database_identity_json,lower(hex(zeroblob(32))),
						'/unused-replacement','approve-for-me','starting',1,'creator',owner_pid,owner_start_identity,'incomplete'
						FROM member_runs WHERE run_id=21`)
					return nil
				}
			case "registry rejects deregistration after close":
				deleteTestSQL(t, f.conn, `CREATE TEMP TRIGGER veto_member_removal BEFORE DELETE ON member_placements
					WHEN OLD.member_id=12 BEGIN SELECT RAISE(ABORT,'fixture deregistration failure'); END;`)
			case "restore fails after commit":
				h.restoreError = errors.New("fixture resize refused")
			}
			pane, warning, err := EndMember(f.conn, f.url, &snapshot, held, layout, h, f.deadline, scope)
			deleteTestError(t, err, tc.detail)
			if !slices.Equal(h.calls, tc.calls) {
				t.Fatalf("host effects=%v, want %v", h.calls, tc.calls)
			}
			wantMember := "active:1"
			if tc.deleted {
				wantMember = "deregistered:0"
				if pane != "%12 (killed)" || !slices.Equal(h.survivors, []string{"%11"}) || h.director != "%11" {
					t.Fatalf("pane=%q survivors=%v Director=%q", pane, h.survivors, h.director)
				}
			}
			if got := f.memberState(t, 12); got != wantMember || !f.conn.GetAutocommit() {
				t.Fatalf("persisted member=%q, want %q (autocommit=%t)", got, wantMember, f.conn.GetAutocommit())
			}
			if tc.name == "restore fails after commit" {
				const expected = "Member 12 was deregistered. Layout restoration failed for window @1: fixture resize refused"
				if warning != expected {
					t.Fatalf("warning=%q, want %q", warning, expected)
				}
			} else if warning != "" {
				t.Fatalf("unexpected warning: %s", warning)
			}
		})
	}
}

func TestFleetDeletionReportsCommittedWorkerAndRetriesInLockOrder(t *testing.T) {
	for _, changed := range []bool{false, true} {
		name := "second close fails"
		if changed {
			name = "pending member gains placement after first close"
		}
		t.Run(name, func(t *testing.T) {
			f := newDeleteTestFixture(t, 3)
			order := f.orderedPanes(t, 12, 13, 14)
			h := f.newHost(t)
			if changed {
				deleteTestSQL(t, f.conn, fmt.Sprintf(`CREATE TEMP TRIGGER placement_change AFTER UPDATE OF status ON members
					WHEN NEW.member_id=%d AND NEW.status='deregistered' BEGIN
					UPDATE member_placements SET mux_pane_id='%%19',mux_window_id='@1',mux_window_name='main' WHERE member_id=19; END;`, order[0].id))
			} else {
				h.onClose = func(pane string) error {
					if pane == order[1].pane {
						return errors.New("fixture close refused")
					}
					return nil
				}
			}
			_, _, err := DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, time.Second, h)
			deleteTestError(t, err, fmt.Sprintf("Members already deleted: %d.", order[0].id))
			deleteTestError(t, err, fmt.Sprintf("member %d:", order[1].id))
			wantClosed := []string{order[0].pane, order[1].pane}
			if changed {
				deleteTestError(t, err, "placement or runtime ownership changed during cleanup")
				wantClosed = wantClosed[:1]
				deleteTestSQL(t, f.conn, `DROP TRIGGER placement_change;
					UPDATE member_placements SET mux_pane_id=NULL,mux_window_id=NULL,mux_window_name=NULL WHERE member_id=19;`)
			}
			if !slices.Equal(h.closed, wantClosed) || f.memberState(t, order[0].id) != "deregistered:0" ||
				f.memberState(t, order[1].id) != "active:1" || f.memberState(t, order[2].id) != "active:1" || f.fleetDeleted(t) {
				t.Fatalf("failed teardown closed %v, want %v and only the first worker deregistered", h.closed, wantClosed)
			}
			retry := f.newHost(t)
			result, warnings, err := DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, time.Second, retry)
			if err != nil || len(warnings) != 0 || result.DeregisteredCount != 4 || !f.fleetDeleted(t) ||
				!slices.Equal(retry.closed, []string{order[1].pane, order[2].pane}) {
				t.Fatalf("retry=%+v warnings=%v error=%v panes=%v", result, warnings, err, retry.closed)
			}
			want := []DeletedMember{{MemberID: order[1].id, PaneStatus: order[1].pane + " (killed)"},
				{MemberID: order[2].id, PaneStatus: order[2].pane + " (killed)"}, {MemberID: 19, PaneStatus: "(pending — no pane)"}}
			slices.SortFunc(want, func(a, b DeletedMember) int { return int(a.MemberID - b.MemberID) })
			if !slices.Equal(result.Members, want) {
				t.Fatalf("reported members=%+v, want %+v", result.Members, want)
			}
		})
	}
}

func TestFleetFinalizationRollsBackBoundPreviewAndPreservesEarlierCleanup(t *testing.T) {
	f := newDeleteTestFixture(t, 1)
	f.seedBoundPreview(t)
	before := f.messageState(t)
	deleteTestSQL(t, f.conn, `CREATE TEMP TRIGGER veto_finalization BEFORE UPDATE OF deleted_at ON fleets
		BEGIN SELECT RAISE(ABORT,'fixture fleet finalization rejected'); END;`)
	h := f.newHost(t)
	_, warnings, err := DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, time.Second, h)
	deleteTestError(t, err, "fixture fleet finalization rejected")
	if len(warnings) != 0 || !slices.Equal(h.closed, []string{"%12"}) || f.memberState(t, 12) != "deregistered:0" ||
		f.memberState(t, 11) != "active:1" || f.fleetDeleted(t) || f.messageState(t) != before || f.boundSession(t) != "1" {
		t.Fatalf("non-atomic finalization: panes=%v warnings=%v messages=%s", h.closed, warnings, f.messageState(t))
	}
	deleteTestSQL(t, f.conn, "DROP TRIGGER veto_finalization")
	retry := f.newHost(t)
	result, warnings, err := DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, time.Second, retry)
	const headWarning = "Director message 51: preview delivery uncertain after fleet deletion"
	if err != nil || result.DeregisteredCount != 2 || !slices.Equal(warnings, []string{headWarning}) ||
		len(retry.calls) != 0 || !f.fleetDeleted(t) || f.boundSession(t) != "none" {
		t.Fatalf("retry=%+v warnings=%v error=%v host effects=%v", result, warnings, err, retry.calls)
	}
	want := `[[51,"uncertain","` + deleteTestStamp + `",null,"head"],[52,"queued","` + deleteTestStamp + `",null,"later"]]`
	if got := f.messageState(t); got != want {
		t.Fatalf("remaining history=%s, want %s", got, want)
	}
	idempotent := f.newHost(t)
	result, warnings, err = DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, time.Second, idempotent)
	if err != nil || result.DeregisteredCount != 0 || len(result.Members) != 0 || len(warnings) != 0 ||
		len(idempotent.calls) != 0 || f.messageState(t) != want {
		t.Fatalf("idempotent teardown=%+v warning=%v error=%v", result, warnings, err)
	}
}

func TestFleetMuxPreflightPrecedesRecoveryAndSkipsRegistryOnlyTeardown(t *testing.T) {
	for _, placed := range []int{0, 1} {
		t.Run(fmt.Sprintf("%d placed workers", placed), func(t *testing.T) {
			f := newDeleteTestFixture(t, placed)
			if placed != 0 {
				f.seedRun(t, true)
			}
			h := f.newHost(t)
			h.preflightError = errors.New("fixture tmux absent")
			result, warnings, err := DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, time.Second, h)
			if placed == 0 {
				if err != nil || result.DeregisteredCount != 2 || len(warnings) != 0 || len(h.calls) != 0 || !f.fleetDeleted(t) {
					t.Fatalf("registry-only teardown=%+v warnings=%v error=%v host=%v", result, warnings, err, h.calls)
				}
			} else {
				deleteTestError(t, err, "fixture tmux absent")
				if !slices.Equal(h.calls, []string{"preflight"}) || f.fleetDeleted(t) || f.memberState(t, 12) != "active:1" {
					t.Fatalf("preflight error allowed teardown effects: %v", h.calls)
				}
			}
		})
	}
}

func TestFleetDeletionBusyLayoutStopsBeforeHostAndReleasesPaneLocks(t *testing.T) {
	f := newDeleteTestFixture(t, 2)
	blocked, err := panelock.TryAcquireLayout(f.url, 1)
	if err != nil || blocked == nil {
		t.Fatalf("hold layout lock: %v", err)
	}
	defer deleteTestClose(t, blocked)
	h := f.newHost(t)
	_, warnings, err := DeleteFleetWithHost(f.conn, f.url, 1, f.deadline, 25*time.Millisecond, h)
	deleteTestError(t, err, "pane layout remained busy")
	if len(h.calls) != 0 || len(warnings) != 0 || f.fleetDeleted(t) {
		t.Fatalf("busy layout allowed teardown effects: host=%v warnings=%v", h.calls, warnings)
	}
	for _, member := range []int64{11, 12, 13} {
		placement := deleteTestActiveMember(t, f.reader, member).Placement
		lock, err := panelock.TryAcquirePane(f.url, deleteTestTarget(placement))
		if err != nil || lock == nil {
			t.Fatalf("failed teardown leaked the pane lock for member %d: %v", member, err)
		}
		deleteTestClose(t, lock)
	}
}

type deleteTestFixture struct {
	conn, reader *sqlite3.Conn
	url          string
	deadline     time.Time
}

func newDeleteTestFixture(t *testing.T, placed int) deleteTestFixture {
	t.Helper()
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(root, "teardown.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := deleteTestOpen(t, path)
	deleteTestSQL(t, conn, `
		INSERT INTO fleets(fleet_id,name,created_at) VALUES (1,'Fixture','2026-01-01T00:00:00Z');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
			(11,1,'Director','active','2026-01-01T00:00:00Z'),(19,1,'Pending','active','2026-01-01T00:00:00Z');
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_placements (member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent) VALUES
			(11,'main','@1','main',0,'left','%11','tmux','fixture','codex'),
			(19,'main',NULL,NULL,0,'right',NULL,'tmux','fixture','codex');`)
	for i := range placed {
		id := 12 + i
		deleteTestSQL(t, conn, fmt.Sprintf(`
			INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES (%[1]d,1,'Worker %[1]d','active','2026-01-01T00:00:00Z');
			INSERT INTO member_placements (member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent)
			VALUES (%[1]d,'main','@1','main',0,'right','%%%[1]d','tmux','fixture','codex');`, id))
	}
	return deleteTestFixture{conn: conn, reader: deleteTestOpen(t, path), url: "sqlite:///" + path, deadline: time.Now().Add(5 * time.Second)}
}

func (f deleteTestFixture) seedRun(t *testing.T, live bool) {
	t.Helper()
	process, err := host.InspectProcess(os.Getpid())
	if err != nil || process == nil {
		t.Fatalf("inspect test process: %v", err)
	}
	start := process.Identity.StartIdentity
	if !live {
		start += "-expired-fixture"
	}
	identity := deleteTestIdentity(t, f.conn)
	deleteTestSQL(t, f.conn, fmt.Sprintf(`INSERT INTO member_runs (run_id,member_id,fleet_id,director_member_id,backend,
		database_identity_json,launch_nonce,runtime_path,resolved_mode,status,owner_epoch,owner_kind,owner_pid,owner_start_identity,
		cleanup_state,runner_pid,runner_start_identity)
		VALUES (21,12,1,11,'codex',%[1]s,lower(hex(zeroblob(32))),'/unused-fixture','approve-for-me','running',2,'runner',
		%[2]d,%[3]s,'incomplete',%[2]d,%[3]s);`, sqlite3.Quote(identity), process.Identity.PID, sqlite3.Quote(start)))
}

func (f deleteTestFixture) seedBoundPreview(t *testing.T) {
	t.Helper()
	deleteTestSQL(t, f.conn, fmt.Sprintf(`INSERT INTO director_sessions (session_id,runner_pid,runner_started_at,executable_identity,
		native_pid,native_started_at,database_identity,coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id,fleet_id)
		VALUES ('fixture',1,'launcher','exe',2,'native',%s,'codex','tmux','fixture','main','@1','%%11',1);
		INSERT INTO messages (message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text,preview_reserved_at) VALUES
			(51,11,11,'%s','queued','%s','head','%s'),(52,11,11,'%s','queued','%s','later',NULL);`,
		sqlite3.Quote(deleteTestIdentity(t, f.conn)), deleteTestStamp, deleteTestStamp, deleteTestStamp, deleteTestStamp, deleteTestStamp))
}

func (f deleteTestFixture) hold(t *testing.T, placement broker.Placement) (*panelock.PaneLock, *panelock.LayoutLock) {
	t.Helper()
	pane, err := panelock.TryAcquirePane(f.url, deleteTestTarget(placement))
	if err != nil || pane == nil {
		t.Fatalf("hold private pane lock: %v", err)
	}
	t.Cleanup(func() { deleteTestClose(t, pane) })
	layout, err := panelock.TryAcquireLayout(f.url, 1)
	if err != nil || layout == nil {
		t.Fatalf("hold private layout lock: %v", err)
	}
	t.Cleanup(func() { deleteTestClose(t, layout) })
	return pane, layout
}

type deleteTestOrderedPane struct {
	id         int64
	pane, path string
}

func (f deleteTestFixture) orderedPanes(t *testing.T, members ...int64) []deleteTestOrderedPane {
	t.Helper()
	order := make([]deleteTestOrderedPane, 0, len(members))
	for _, id := range members {
		placement := deleteTestActiveMember(t, f.conn, id).Placement
		lockPath, err := panelock.LockPath(f.url, deleteTestTarget(placement))
		if err != nil || placement.MuxPaneID == nil {
			t.Fatalf("lock path for member %d: %v", id, err)
		}
		order = append(order, deleteTestOrderedPane{id: id, pane: *placement.MuxPaneID, path: lockPath})
	}
	slices.SortFunc(order, func(a, b deleteTestOrderedPane) int { return strings.Compare(a.path, b.path) })
	return order
}

func (f deleteTestFixture) memberState(t *testing.T, id int64) string {
	t.Helper()
	return deleteTestText(t, f.reader, fmt.Sprintf(`SELECT status || ':' || (SELECT count(*) FROM member_placements WHERE member_id=%d)
		FROM members WHERE member_id=%d`, id, id))
}

func (f deleteTestFixture) fleetDeleted(t *testing.T) bool {
	t.Helper()
	return deleteTestText(t, f.reader, "SELECT deleted_at IS NOT NULL FROM fleets WHERE fleet_id=1") == "1"
}

func (f deleteTestFixture) boundSession(t *testing.T) string {
	t.Helper()
	return deleteTestText(t, f.reader, "SELECT COALESCE(fleet_id,'none') FROM director_sessions WHERE session_id='fixture'")
}

func (f deleteTestFixture) messageState(t *testing.T) string {
	t.Helper()
	return deleteTestText(t, f.reader, `SELECT json_group_array(json_array(message_id,status_state,status_timestamp,preview_reserved_at,text))
		FROM (SELECT * FROM messages ORDER BY message_id)`)
}

type deleteTestHost struct {
	t                            *testing.T
	url                          string
	shutdown                     ShutdownOutcome
	outcome                      RecoveryOutcome
	badProof                     bool
	preflightError, restoreError error
	afterRecovery                func()
	onClose                      func(string) error
	calls, closed, survivors     []string
	director                     string
}

func (f deleteTestFixture) newHost(t *testing.T) *deleteTestHost {
	return &deleteTestHost{t: t, url: f.url, shutdown: NewShutdownOutcome(nil, nil), outcome: Recovered}
}

func (h *deleteTestHost) Preflight(_ *sqlite3.Conn, _ int64) error {
	h.calls = append(h.calls, "preflight")
	return h.preflightError
}

func (h *deleteTestHost) Shutdown(conn *sqlite3.Conn, run broker.RunRecord, _ time.Time) (ShutdownOutcome, error) {
	h.calls = append(h.calls, "shutdown")
	h.assertHeld(deleteTestActiveMember(h.t, conn, run.MemberID).Placement)
	return h.shutdown, nil
}

func (h *deleteTestHost) Recover(conn *sqlite3.Conn, url string, run broker.RunRecord, placement broker.Placement, held *panelock.PaneLock, _ time.Time) (RecoveryCompletion, error) {
	h.calls = append(h.calls, "recover")
	if err := held.ValidateBinding(url, deleteTestTarget(placement)); err != nil {
		h.t.Fatal(err)
	}
	if h.outcome == Recovered && !h.badProof {
		deleteTestSQL(h.t, conn, fmt.Sprintf(`UPDATE member_runs SET status='exited',cleanup_state='complete',exit_code=0,
			ended_at='%s',owner_kind='reconciler',owner_epoch=owner_epoch+1 WHERE run_id=%d`, deleteTestStamp, run.RunID))
		current, err := broker.GetRun(conn, run.RunID)
		if err != nil {
			h.t.Fatal(err)
		}
		run = current
	}
	if h.badProof {
		run.LaunchNonce = strings.Repeat("b", 64)
	}
	if h.afterRecovery != nil {
		h.afterRecovery()
	}
	return RecoveryCompletion{Run: run, Report: RecoveryReport{MemberID: run.MemberID, RunID: run.RunID, Status: run.Status, Outcome: h.outcome}}, nil
}

func (h *deleteTestHost) ClosePane(placement broker.Placement, _ time.Time) error {
	h.assertHeld(placement)
	pane := *placement.MuxPaneID
	h.calls = append(h.calls, "close:"+pane)
	h.closed = append(h.closed, pane)
	if h.onClose != nil {
		return h.onClose(pane)
	}
	return nil
}

func (h *deleteTestHost) RestoreLayout(survivors []string, director *string) error {
	h.calls = append(h.calls, "restore")
	h.survivors = slices.Clone(survivors)
	if director != nil {
		h.director = *director
	}
	return h.restoreError
}

func (h *deleteTestHost) assertHeld(placement broker.Placement) {
	h.t.Helper()
	lock, err := panelock.TryAcquirePane(h.url, deleteTestTarget(placement))
	if lock != nil {
		deleteTestClose(h.t, lock)
		h.t.Fatal("deletion called the host without holding the member pane lock")
	}
	if err != nil {
		h.t.Fatal(err)
	}
}

func deleteTestTarget(placement broker.Placement) panelock.Target {
	return panelock.Target{Backend: placement.Backend, MuxSession: placement.MuxSession, MuxPaneID: placement.MuxPaneID}
}

type deleteTestMuxStep struct {
	args  []string
	reply string
}

type deleteTestMuxRunner struct {
	t     *testing.T
	steps []deleteTestMuxStep
}

func (*deleteTestMuxRunner) BinaryExists(binary string) bool { return binary == "tmux" }

func (r *deleteTestMuxRunner) Run(args []string) (string, error) { return r.RunFor(args, 0) }

func (r *deleteTestMuxRunner) RunFor(args []string, timeout time.Duration) (string, error) {
	r.t.Helper()
	if len(r.steps) == 0 {
		r.t.Fatalf("unexpected native argv %q", args)
	}
	step := r.steps[0]
	r.steps = r.steps[1:]
	want := append([]string{"tmux", "-S", "fixture"}, step.args...)
	if !slices.Equal(args, want) || timeout <= 0 || timeout > 5*time.Second {
		r.t.Fatalf("native argv=%q timeout=%v, want %q within deadline", args, timeout, want)
	}
	return step.reply, nil
}

func deleteTestOpen(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { deleteTestClose(t, conn) })
	return conn
}

func deleteTestActiveMember(t *testing.T, conn *sqlite3.Conn, id int64) broker.MemberRecord {
	t.Helper()
	member, err := broker.ActiveMember(conn, id)
	if err != nil {
		t.Fatal(err)
	}
	return member
}

func deleteTestIdentity(t *testing.T, conn *sqlite3.Conn) string {
	t.Helper()
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	data, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func deleteTestSQL(t *testing.T, conn *sqlite3.Conn, query string) {
	t.Helper()
	if err := conn.Exec(query); err != nil {
		t.Fatal(err)
	}
}

func deleteTestText(t *testing.T, conn *sqlite3.Conn, query string) string {
	t.Helper()
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer deleteTestClose(t, stmt)
	if !stmt.Step() {
		t.Fatalf("query %q returned no rows: %v", query, stmt.Err())
	}
	return stmt.ColumnText(0)
}

func deleteTestClose(t *testing.T, closer io.Closer) {
	t.Helper()
	if err := closer.Close(); err != nil {
		t.Error(err)
	}
}

func deleteTestError(t *testing.T, err error, detail string) {
	t.Helper()
	if detail == "" && err == nil || detail != "" && err != nil && strings.Contains(err.Error(), detail) {
		return
	}
	t.Fatalf("error=%v, want %q", err, detail)
}
