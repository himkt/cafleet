//go:build darwin || linux

package director

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestAttachRollsBackChildPublicationFailureAndPersistsFullSession(t *testing.T) {
	conn, path := sessionTestDB(t)
	reader := sessionTestOpen(t, path)
	child := sessionTestChild(t)
	sessionTestExec(t, conn, `CREATE TEMP TRIGGER reject_child BEFORE UPDATE OF native_pid ON director_sessions
		BEGIN SELECT RAISE(ABORT, 'injected child publication fault'); END`)
	if _, err := Attach(conn, "codex", sessionTestServer(), sessionTestContext(), child.identity); err == nil || !strings.Contains(err.Error(), "injected child publication fault") {
		t.Fatalf("failed attachment returned %v", err)
	}
	if got := sessionTestScalar(t, reader, "SELECT count(*) FROM director_sessions"); got != "0" || !conn.GetAutocommit() {
		t.Fatalf("failed attachment left %s sessions, autocommit=%t", got, conn.GetAutocommit())
	}
	sessionTestExec(t, conn, "DROP TRIGGER reject_child")
	attached := sessionTestAttach(t, conn, child)
	current, err := storage.ReadIdentity(reader)
	if err != nil {
		t.Fatal(err)
	}
	runner := sessionTestIdentity(t, os.Getpid())
	if len(attached.ID) != 32 || attached.Runner != runner || attached.Native == nil || *attached.Native != child.identity ||
		!attached.Database.Same(current) || attached.Agent != "codex" || attached.Server != sessionTestServer() || attached.Context != sessionTestContext() {
		t.Fatalf("unexpected successful attachment: %+v", attached)
	}
	stored, fleet, err := ReadSession(reader, runner)
	if err != nil || fleet != nil || !reflect.DeepEqual(stored, attached) {
		t.Fatalf("stored attachment = %+v, fleet %v, %v; want %+v", stored, fleet, err, attached)
	}
	info, err := os.Stat(sessionTestExecutable(t))
	if err != nil {
		t.Fatal(err)
	}
	metadata, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("test executable has no device and inode metadata")
	}
	wantExecutable := fmt.Sprintf("%d:%d", uint64(metadata.Dev), uint64(metadata.Ino))
	if got := sessionTestScalar(t, reader, "SELECT executable_identity FROM director_sessions"); got != wantExecutable {
		t.Fatalf("executable identity = %q, want %q", got, wantExecutable)
	}
}

func TestPublishChildRequiresLiveGenerationAndPublishesOnlyOnce(t *testing.T) {
	conn, _ := sessionTestDB(t)
	starting, err := StartSession(conn, "codex", sessionTestServer(), sessionTestContext())
	if err != nil {
		t.Fatal(err)
	}
	stored, fleet, err := ReadSession(conn, starting.Runner)
	if err != nil || fleet != nil || stored == nil || stored.Native != nil || starting.Native != nil {
		t.Fatalf("initial session = %+v, fleet %v, %v", stored, fleet, err)
	}
	_, err = starting.Binding(conn)
	sessionTestError(t, err, "missing native Director")
	child := sessionTestChild(t)
	stale := child.identity
	stale.StartIdentity += ":stale"
	sessionTestError(t, starting.PublishChild(conn, stale), "native Director exited during launch")
	dead := sessionTestChild(t)
	dead.stop(t)
	sessionTestError(t, starting.PublishChild(conn, dead.identity), "native Director exited during launch")
	if got := sessionTestScalar(t, conn, "SELECT count(*) FROM director_sessions WHERE native_pid IS NOT NULL"); got != "0" || starting.Native != nil {
		t.Fatalf("rejected publication set native identity: durable=%s, snapshot=%v", got, starting.Native)
	}
	if err := starting.PublishChild(conn, child.identity); err != nil {
		t.Fatal(err)
	}
	other := sessionTestChild(t)
	sessionTestError(t, starting.PublishChild(conn, other.identity), "Director launch already published or missing")
	stored, _, err = ReadSession(conn, starting.Runner)
	if err != nil || stored == nil || stored.Native == nil || *stored.Native != child.identity || !reflect.DeepEqual(stored, starting) {
		t.Fatalf("repeated publication changed the session: %+v, %v", stored, err)
	}
}

func TestReadSessionRequiresRunnerGenerationAndOtherLauncherExecutable(t *testing.T) {
	conn, _ := sessionTestDB(t)
	child := sessionTestChild(t)
	attached := sessionTestAttach(t, conn, child)
	stale := attached.Runner
	stale.StartIdentity += ":stale"
	_, _, err := ReadSession(conn, stale)
	sessionTestError(t, err, "Director launch not found; select the same database as cafleet launch")
	other := sessionTestChild(t).identity
	sessionTestExec(t, conn, fmt.Sprintf("UPDATE director_sessions SET runner_pid=%d, runner_started_at=%s", other.PID, sqlite3.Quote(other.StartIdentity)))
	if stored, _, err := ReadSession(conn, other); err != nil || stored == nil || stored.Runner != other {
		t.Fatalf("read session for other launcher of same binary = %+v, %v", stored, err)
	}
	sessionTestExec(t, conn, "UPDATE director_sessions SET executable_identity='0:0'")
	_, _, err = ReadSession(conn, other)
	sessionTestError(t, err, "Director launch executable changed")
}

func TestSessionRequiresBothDurableAndFileIdentity(t *testing.T) {
	conn, path := sessionTestDB(t)
	attached := sessionTestAttach(t, conn, sessionTestChild(t))
	assertRefusal := func(db *sqlite3.Conn) {
		t.Helper()
		if _, _, err := ReadSession(db, attached.Runner); err == nil {
			t.Fatal("session read accepted the displaced database")
		}
		if _, err := attached.Binding(db); err == nil {
			t.Fatal("binding accepted the displaced database")
		}
		if err := attached.Remove(db); err == nil {
			t.Fatal("removal accepted the displaced database")
		}
		if got := sessionTestScalar(t, db, "SELECT count(*) FROM director_sessions"); got != "1" {
			t.Fatalf("refusal left %s sessions, want the original session", got)
		}
	}
	sessionTestExec(t, conn, `UPDATE runtime_database_identity
		SET instance_id=CASE WHEN instance_id=printf('%032x',0) THEN printf('%032x',1) ELSE printf('%032x',0) END`)
	assertRefusal(conn)
	sessionTestExec(t, conn, "UPDATE runtime_database_identity SET instance_id="+sqlite3.Quote(attached.Database.InstanceID))
	copyPath := filepath.Join(filepath.Dir(path), "copied.db")
	sessionTestExec(t, conn, "VACUUM INTO "+sqlite3.Quote(copyPath))
	copied := sessionTestOpen(t, copyPath)
	if got := sessionTestScalar(t, copied, "SELECT instance_id FROM runtime_database_identity"); got != attached.Database.InstanceID {
		t.Fatalf("copy does not preserve fixture instance ID: %q", got)
	}
	assertRefusal(copied)
	if err := os.Rename(copyPath, path); err != nil {
		t.Fatal(err)
	}
	assertRefusal(conn)
	assertRefusal(sessionTestOpen(t, path))
}

func TestRegistrationBindsWithinCallerTransaction(t *testing.T) {
	conn, path := sessionTestDB(t)
	peer := sessionTestOpen(t, path)
	attached := sessionTestAttach(t, conn, sessionTestChild(t))
	contender, _, err := ReadSession(peer, attached.Runner)
	if err != nil {
		t.Fatal(err)
	}
	reg := Registration{Session: attached}
	if err := reg.RequireUnbound(conn); err != nil {
		t.Fatal(err)
	}
	if binding, err := attached.Binding(peer); err != nil || binding != nil {
		t.Fatalf("unbound session = %+v, %v", binding, err)
	}
	for _, commit := range []bool{false, true} {
		tx, err := conn.BeginImmediate()
		if err != nil {
			t.Fatal(err)
		}
		defer tx.Rollback()
		sessionTestInsertFleet(t, conn)
		if err := reg.Bind(conn, 1); err != nil {
			t.Fatal(err)
		}
		if binding, err := attached.Binding(peer); err != nil || binding != nil {
			t.Fatalf("peer saw uncommitted binding %+v, %v", binding, err)
		}
		if !commit {
			if err := tx.Rollback(); err != nil {
				t.Fatal(err)
			}
			if err := reg.RequireUnbound(conn); err != nil {
				t.Fatalf("registration after rollback: %v", err)
			}
			continue
		}
		if err := tx.Commit(); err != nil {
			t.Fatal(err)
		}
	}
	binding, err := attached.Binding(peer)
	if err != nil || binding == nil || binding.FleetID != 1 || binding.DirectorID != 10 || binding.Placement.MuxPaneID == nil || *binding.Placement.MuxPaneID != "%5" {
		t.Fatalf("committed binding = %+v, %v", binding, err)
	}
	competing := Registration{Session: contender}
	const alreadyBound = "cafleet launch already bound to fleet 1 director=10"
	sessionTestError(t, competing.RequireUnbound(peer), alreadyBound)
	sessionTestError(t, competing.Bind(peer, 2), alreadyBound)
}

func TestBindingRejectsChangedSessionPlacementAndNativeExit(t *testing.T) {
	conn, _ := sessionTestDB(t)
	child := sessionTestChild(t)
	attached := sessionTestAttach(t, conn, child)
	sessionTestBind(t, conn, attached)
	for _, assignment := range []string{
		"backend='herdr'", "mux_server='other'", "coding_agent='claude'", "mux_session='other'", "mux_window_id='@2'", "mux_pane_id='%6'",
	} {
		t.Run(assignment, func(t *testing.T) {
			tx, err := conn.BeginImmediate()
			if err != nil {
				t.Fatal(err)
			}
			defer tx.Rollback()
			sessionTestExec(t, conn, "UPDATE member_placements SET "+assignment+" WHERE member_id=10")
			_, err = attached.Binding(conn)
			sessionTestError(t, err, "Director placement changed")
		})
	}
	sessionTestExec(t, conn, "UPDATE director_sessions SET mux_server='changed'")
	_, err := attached.Binding(conn)
	sessionTestError(t, err, "Director session identity changed")
	sessionTestError(t, (Registration{Session: attached}).RequireUnbound(conn), "Director launch identity changed")
	sessionTestError(t, attached.Remove(conn), "Director session identity changed")
	if got := sessionTestScalar(t, conn, "SELECT count(*) FROM director_sessions"); got != "1" {
		t.Fatalf("stale session removed the current row: %s remain", got)
	}
	sessionTestExec(t, conn, "UPDATE director_sessions SET mux_server="+sqlite3.Quote(attached.Server.Name))
	child.stop(t)
	_, err = attached.Binding(conn)
	sessionTestError(t, err, "native Director exited")
	sessionTestError(t, (Registration{Session: attached}).RequireUnbound(conn), "Director launch identity changed")
}

func TestRemoveRollsBackFailureAndKeepsTheBoundFleet(t *testing.T) {
	conn, path := sessionTestDB(t)
	reader := sessionTestOpen(t, path)
	child := sessionTestChild(t)
	attached := sessionTestAttach(t, conn, child)
	sessionTestBind(t, conn, attached)
	child.stop(t)
	sessionTestExec(t, conn, `CREATE TEMP TRIGGER reject_remove BEFORE DELETE ON director_sessions
		BEGIN SELECT RAISE(ABORT, 'injected removal failure'); END`)
	if err := attached.Remove(conn); err == nil || !strings.Contains(err.Error(), "injected removal failure") {
		t.Fatalf("failed removal returned %v", err)
	}
	if got := sessionTestScalar(t, reader, "SELECT fleet_id FROM director_sessions"); got != "1" || !conn.GetAutocommit() {
		t.Fatalf("failed removal left fleet binding %q, autocommit=%t", got, conn.GetAutocommit())
	}
	sessionTestExec(t, conn, "DROP TRIGGER reject_remove")
	for range 2 {
		if err := attached.Remove(conn); err != nil {
			t.Fatal(err)
		}
	}
	if got := sessionTestScalar(t, reader, "SELECT count(*) FROM director_sessions"); got != "0" {
		t.Fatalf("successful removal left %s sessions", got)
	}
	if got := sessionTestScalar(t, reader, "SELECT director_member_id FROM fleets WHERE fleet_id=1"); got != "10" {
		t.Fatalf("removal changed the fleet's Director: %q", got)
	}
}

func sessionTestServer() mux.CallerServer {
	return mux.CallerServer{Backend: "tmux", Name: "/tmp/fixture.sock"}
}

func sessionTestContext() mux.PaneContext {
	return mux.PaneContext{Session: "main", WindowID: "@1", PaneID: "%5"}
}

func sessionTestAttach(t *testing.T, conn *sqlite3.Conn, child *sessionChildFixture) *Session {
	t.Helper()
	session, err := Attach(conn, "codex", sessionTestServer(), sessionTestContext(), child.identity)
	if err != nil || session == nil {
		t.Fatalf("attach fixture: %+v, %v", session, err)
	}
	return session
}

func sessionTestBind(t *testing.T, conn *sqlite3.Conn, session *Session) {
	t.Helper()
	tx, err := conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	sessionTestInsertFleet(t, conn)
	if err := (Registration{Session: session}).Bind(conn, 1); err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
}

func sessionTestInsertFleet(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	sessionTestExec(t, conn, `INSERT INTO fleets(fleet_id,name,created_at) VALUES (1,'bound','2026-12-19T12:00:00.000000+00:00');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES (10,1,'Director','active','2026-12-19T12:00:00.000000+00:00');
		UPDATE fleets SET director_member_id=10 WHERE fleet_id=1;
		INSERT INTO member_placements(member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent)
		VALUES (10,'main','@1','bound',0,'left','%5','tmux','/tmp/fixture.sock','codex')`)
}

func sessionTestDB(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "director.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := sessionTestOpen(t, path)
	return conn, path
}

func sessionTestOpen(t *testing.T, path string) *sqlite3.Conn {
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

func sessionTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func sessionTestScalar(t *testing.T, conn *sqlite3.Conn, sql string) string {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() {
		t.Fatalf("query %q returned no row: %v", sql, stmt.Err())
	}
	return stmt.ColumnText(0)
}

func sessionTestIdentity(t *testing.T, pid int) host.ProcessIdentity {
	t.Helper()
	info, err := host.InspectProcess(pid)
	if err != nil || info == nil || info.Zombie {
		t.Fatalf("inspect live fixture process %d: %+v, %v", pid, info, err)
	}
	return info.Identity
}

func sessionTestExecutable(t *testing.T) string {
	t.Helper()
	path, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	return path
}

type sessionChildFixture struct {
	cmd      *exec.Cmd
	input    io.WriteCloser
	identity host.ProcessIdentity
}

func sessionTestChild(t *testing.T) *sessionChildFixture {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	t.Cleanup(cancel)
	cmd := exec.CommandContext(ctx, sessionTestExecutable(t), "-test.run=^TestDirectorSessionHelper$")
	cmd.Env = append(os.Environ(), "CAFLEET_TEST_DIRECTOR_SESSION_CHILD=1")
	input, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	child := &sessionChildFixture{cmd: cmd, input: input}
	t.Cleanup(func() { child.stop(t) })
	child.identity = sessionTestIdentity(t, cmd.Process.Pid)
	return child
}

func (child *sessionChildFixture) stop(t *testing.T) {
	t.Helper()
	if child.cmd.ProcessState == nil {
		if err := child.input.Close(); err != nil {
			t.Error(err)
		}
		if err := child.cmd.Wait(); err != nil {
			t.Errorf("wait for private native Director: %v", err)
		}
	}
}

func TestDirectorSessionHelper(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_DIRECTOR_SESSION_CHILD") != "1" {
		return
	}
	if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
		t.Fatal(err)
	}
}

func sessionTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
