package doctor

import (
	"crypto/sha256"
	"encoding/base32"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

const doctorRuntimeNonce = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

const doctorRuntimeDirectorPlacement = `
	INSERT INTO member_placements
		(member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent)
	VALUES (11,'fixture',NULL,NULL,0,'left',NULL,'tmux','/private/stub','codex');`

func TestRuntimeChecksSelectLatestRunBeforeExcludingTerminalMembers(t *testing.T) {
	f := newDoctorRuntimeFixture(t)
	f.insertRun(t, 21, 12, "starting")
	f.insertRun(t, 22, 12, "failed")
	f.insertRun(t, 24, 13, "prepared")
	f.insertRun(t, 23, 14, "recovering")
	f.insertRun(t, 25, 15, "starting")
	doctorExecDB(t, f.writer, "UPDATE members SET status='deregistered' WHERE member_id=15")

	rows := f.read(t, true)
	want := []Check{
		{Name: "member.13.runtime", Status: "info", Detail: "run=24 status=prepared: not probed"},
		{Name: "member.13.geometry", Status: "info", Detail: "run=24 geometry=unavailable"},
		{Name: "member.14.runtime", Status: "info", Detail: "run=23 status=recovering: not probed"},
		{Name: "member.14.geometry", Status: "info", Detail: "run=23 geometry=unavailable"},
	}
	if !slices.Equal(rows, want) {
		t.Fatalf("runtime rows got %+v, want %+v", rows, want)
	}
}

func TestRuntimeChecksReportUnreachableRunnerWithRecoveryGuidance(t *testing.T) {
	f := newDoctorRuntimeFixture(t)
	f.insertRun(t, 21, 12, "running")
	for _, tc := range []struct {
		name, option string
		explicit     bool
	}{
		{name: "default"},
		{name: "explicit", explicit: true, option: " --database-url '" + f.url + "'"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			rows := f.read(t, tc.explicit)
			if len(rows) != 2 {
				t.Fatalf("expected runtime and geometry rows, got %+v", rows)
			}
			recovery := "inspect with `cafleet member show 12 --json" + tc.option + "`; if it does not recover, run `cafleet member delete 12" + tc.option + "` and create a replacement member"
			const prefix = "run=21 health probe failed: "
			cause, ok := strings.CutPrefix(rows[0].Detail, prefix)
			cause, suffix := strings.CutSuffix(cause, "; "+recovery)
			if rows[0].Name != "member.12.runtime" || rows[0].Status != "error" || !ok || !suffix ||
				!strings.Contains(strings.ToLower(cause), "no such file or directory") {
				t.Errorf("unreachable runner row: %+v", rows[0])
			}
			want := Check{Name: "member.12.geometry", Status: "info", Detail: "run=21 geometry=unavailable"}
			if rows[1] != want {
				t.Errorf("geometry row got %+v, want %+v", rows[1], want)
			}
		})
	}
}

func TestRuntimeChecksRejectMissingDirectorPlacementBeforeContactingRunner(t *testing.T) {
	f := newDoctorRuntimeFixture(t)
	f.insertRun(t, 21, 12, "running")
	listener := f.listenHealth(t)
	doctorExecDB(t, f.writer, "DELETE FROM member_placements WHERE member_id=11")

	rows, err := runtimeChecks(f.openReader(t), f.url, true)
	const wantError = "fleet 1 has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
	if len(rows) != 0 || err == nil || err.Error() != wantError {
		t.Errorf("invalid Director placement: rows=%+v error=%v, want %q", rows, err, wantError)
	}
	// Inspect the nonblocking accept queue after runtimeChecks completes, even if a client closed its end.
	socket, err := listener.SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var ready int
	var pollErr error
	if err := socket.Control(func(fd uintptr) {
		ready, pollErr = unix.Poll([]unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}, 0)
	}); err != nil {
		t.Fatal(err)
	}
	if pollErr != nil {
		t.Fatalf("inspect health socket accept queue: %v", pollErr)
	}
	if ready != 0 {
		t.Fatal("doctor contacted the runner before rejecting the missing Director placement")
	}

	doctorExecDB(t, f.writer, doctorRuntimeDirectorPlacement)
	peer := f.serveHealth(t, listener, "null", "null")
	rows = f.read(t, true)
	if err := <-peer; err != nil {
		t.Fatal(err)
	}
	want := []Check{
		{Name: "member.12.runtime", Status: "info", Detail: "run=21 observation=pending"},
		{Name: "member.12.geometry", Status: "info", Detail: "run=21 geometry=unavailable"},
	}
	if !slices.Equal(rows, want) {
		t.Fatalf("restored placement: rows=%+v, want %+v", rows, want)
	}
}

func TestRuntimeChecksUseLiveHealthAndGeometry(t *testing.T) {
	const empty = `{"visibility":"not_visible","eligibility":"composer_empty","degraded":false,"diagnostic":null,"writer_diagnostic":null,"pending_count":0,"gap_count":0,"gap_open_since":null,"geometry":`
	const unavailable = "run=21 geometry=unavailable"
	const since = "2016-12-31t23:59:60z"
	for _, tc := range []struct {
		name, runStatus, observation, messageDelivery string
		runtimeStatus, runtimeDetail                  string
		geometryStatus, geometryDetail                string
	}{
		{
			name: "pending observation", runStatus: "running", observation: "null", messageDelivery: "null",
			runtimeStatus: "info", runtimeDetail: "run=21 observation=pending",
			geometryStatus: "info", geometryDetail: unavailable,
		},
		{
			name: "healthy observation with independent delivery warning", runStatus: "running",
			observation:     empty + `{"rows":40,"columns":120,"min_rows":24,"min_columns":80,"below_minimum":false}}`,
			messageDelivery: `{"state":"fenced","message_id":51}`,
			runtimeStatus:   "ok", runtimeDetail: "run=21 observation=composer_empty",
			geometryStatus: "ok", geometryDetail: "run=21 rows=40 columns=120",
		},
		{
			name: "undersized pane", runStatus: "running",
			observation:     empty + `{"rows":12,"columns":120,"min_rows":24,"min_columns":80,"below_minimum":true}}`,
			messageDelivery: "null", runtimeStatus: "ok", runtimeDetail: "run=21 observation=composer_empty",
			geometryStatus: "warn", geometryDetail: "run=21 rows=12 columns=120 below the codex minimum 24x80; notifications wait until the pane grows",
		},
		{
			name: "old observation gap with lowercase leap second", runStatus: "degraded",
			observation:     `{"visibility":"unknown","eligibility":"hold:gap","degraded":true,"diagnostic":"sink_unavailable","writer_diagnostic":null,"pending_count":0,"gap_count":1,"gap_open_since":"` + since + `","geometry":null}`,
			messageDelivery: "null", runtimeStatus: "error",
			runtimeDetail:  "run=21 observation=hold:gap diagnostic=sink_unavailable gap_open_since=" + since + "; inspect with `cafleet member show 12 --json`; if it does not recover, run `cafleet member delete 12` and create a replacement member",
			geometryStatus: "info", geometryDetail: unavailable,
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newDoctorRuntimeFixture(t)
			f.insertRun(t, 21, 12, tc.runStatus)
			peer := f.serveHealth(t, f.listenHealth(t), tc.observation, tc.messageDelivery)
			rows := f.read(t, false)
			if err := <-peer; err != nil {
				t.Fatal(err)
			}
			want := []Check{
				{Name: "member.12.runtime", Status: tc.runtimeStatus, Detail: tc.runtimeDetail},
				{Name: "member.12.geometry", Status: tc.geometryStatus, Detail: tc.geometryDetail},
			}
			if tc.messageDelivery != "null" {
				want = append(want, Check{Name: "member.12.delivery", Status: "warn", Detail: "reason=fenced message=51 source=live. Inspect cafleet message show 51 --json and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend."})
			}
			if !slices.Equal(rows, want) {
				t.Fatalf("runtime rows got %+v, want %+v", rows, want)
			}
		})
	}
}

type doctorRuntimeFixture struct {
	writer              *sqlite3.Conn
	path, url, identity string
	namespace           string
	process             host.ProcessIdentity
}

func newDoctorRuntimeFixture(t *testing.T) doctorRuntimeFixture {
	t.Helper()
	// Unix socket paths must fit sockaddr_un even on hosts with long temporary paths.
	dir, err := os.MkdirTemp("/tmp", "cafleet-doctor-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	canonical, err := filepath.EvalSymlinks(dir)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(canonical, "doctor registry.db")
	conn := doctorInitializeConn(t, path)
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("doctor fixture is missing filesystem identity")
	}
	stmt, _, err := conn.Prepare("SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1")
	if err != nil {
		t.Fatal(err)
	}
	if !stmt.Step() {
		stmt.Close()
		t.Fatalf("doctor fixture is missing durable database identity: %v", stmt.Err())
	}
	instance := stmt.ColumnText(0)
	if err := stmt.Close(); err != nil {
		t.Fatal(err)
	}
	name, err := json.Marshal(path)
	if err != nil {
		t.Fatal(err)
	}
	identity := fmt.Sprintf(`{"canonical_path":%s,"device":%d,"inode":%d,"instance_id":%q}`, name, uint64(stat.Dev), uint64(stat.Ino), instance)
	digest := sha256.Sum256([]byte(identity))
	encoded := base32.StdEncoding.WithPadding(base32.NoPadding).EncodeToString(digest[:])
	namespace := filepath.Join(canonical, ".cafleet-runs", strings.ToLower(encoded[:26]))
	if err := os.MkdirAll(namespace, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(namespace, "identity.json"), []byte(identity), 0o600); err != nil {
		t.Fatal(err)
	}
	proc, err := host.InspectProcess(os.Getpid())
	if err != nil || proc == nil {
		t.Fatalf("read current process identity: %v", err)
	}
	doctorExecDB(t, conn, `
		INSERT INTO fleets (fleet_id,name,created_at) VALUES (1,'Doctor','2026-10-26T10:00:00.000000+00:00');
		INSERT INTO members (member_id,fleet_id,name,status,registered_at)
		SELECT id,1,'Member ' || id,'active','2026-10-26T10:00:00.000000+00:00'
		FROM (SELECT 11 AS id UNION ALL SELECT 12 UNION ALL SELECT 13 UNION ALL SELECT 14 UNION ALL SELECT 15 UNION ALL SELECT 16);
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO messages (message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
		VALUES (51,11,12,'2026-10-26T10:00:00.000000+00:00','queued','2026-10-26T10:00:00.000000+00:00','private fixture body');`+doctorRuntimeDirectorPlacement)
	return doctorRuntimeFixture{writer: conn, path: path, url: "sqlite:///" + path, identity: identity, namespace: namespace, process: proc.Identity}
}

func (f doctorRuntimeFixture) insertRun(t *testing.T, runID, memberID int, status string) {
	t.Helper()
	dir := filepath.Join(f.namespace, fmt.Sprint(runID))
	if err := os.Mkdir(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	doctorExecDB(t, f.writer, fmt.Sprintf(`
		INSERT INTO member_runs (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,
			launch_nonce,runtime_path,resolved_mode,status,native_version,owner_epoch,owner_kind,
			owner_pid,owner_start_identity,cleanup_state,runner_pid,runner_start_identity,child_pid,child_start_identity)
		VALUES (%d,%d,1,11,'codex',%s,'%s',%s,'on-request',%s,'0.177.3',2,'runner',%d,%s,'incomplete',%d,%s,%d,%s);`,
		runID, memberID, sqlite3.Quote(f.identity), doctorRuntimeNonce, sqlite3.Quote(dir), sqlite3.Quote(status),
		f.process.PID, sqlite3.Quote(f.process.StartIdentity), f.process.PID, sqlite3.Quote(f.process.StartIdentity), f.process.PID, sqlite3.Quote(f.process.StartIdentity)))
}

func (f doctorRuntimeFixture) read(t *testing.T, explicit bool) []Check {
	t.Helper()
	rows, err := runtimeChecks(f.openReader(t), f.url, explicit)
	if err != nil {
		t.Fatal(err)
	}
	return rows
}

func (f doctorRuntimeFixture) openReader(t *testing.T) *sqlite3.Conn {
	t.Helper()
	conn, err := storage.ReadOnly(f.path, time.Now().Add(5*time.Second))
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

func (f doctorRuntimeFixture) listenHealth(t *testing.T) *net.UnixListener {
	t.Helper()
	path := filepath.Join(f.namespace, "21", "control.sock")
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	return listener
}

func (f doctorRuntimeFixture) serveHealth(t *testing.T, listener *net.UnixListener, observation, delivery string) <-chan error {
	t.Helper()
	if err := listener.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	identity := fmt.Sprintf(`{"database_identity_json":%s,"fleet_id":1,"member_id":12,"director_member_id":11,"run_id":21,"owner_epoch":2,"launch_nonce":"%s"}`, f.identity, doctorRuntimeNonce)
	process := fmt.Sprintf(`{"pid":%d,"start_identity":%q}`, f.process.PID, f.process.StartIdentity)
	request := `{"kind":"health","protocol_version":3,"identity":` + identity + `}`
	reply := fmt.Sprintf(`{"protocol_version":3,"result":{"identity":%s,"runner":%s,"child":%s,"output_seq":17,"observation":%s,"message_delivery":%s}}`, identity, process, process, observation, delivery)
	done := make(chan error, 1)
	go func() { done <- doctorAnswerHealth(listener, request, reply) }()
	return done
}

func doctorAnswerHealth(listener *net.UnixListener, request, reply string) error {
	peer, err := listener.AcceptUnix()
	if err != nil {
		return fmt.Errorf("accept health request: %w", err)
	}
	defer peer.Close()
	if err := peer.SetDeadline(time.Now().Add(2 * time.Second)); err != nil {
		return err
	}
	var header [4]byte
	if _, err := io.ReadFull(peer, header[:]); err != nil {
		return fmt.Errorf("read health request header: %w", err)
	}
	size := binary.BigEndian.Uint32(header[:])
	if size == 0 || size > 65_536 {
		return fmt.Errorf("invalid health request length %d", size)
	}
	body := make([]byte, size)
	if _, err := io.ReadFull(peer, body); err != nil {
		return fmt.Errorf("read health request body: %w", err)
	}
	if string(body) != request {
		return fmt.Errorf("health request got %s, want %s", body, request)
	}
	frame := binary.BigEndian.AppendUint32(nil, uint32(len(reply)))
	_, err = peer.Write(append(frame, reply...))
	return err
}
