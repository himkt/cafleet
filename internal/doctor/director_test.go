package doctor

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	directorTestStamp = "2026-01-01T00:00:00Z"
	directorRecreate  = "; inspect or tear down this fleet, then start a supported Director and register a new fleet"
	directorStale     = "missing or stale sample; check that cafleet launch is responsive and rerun doctor"
	directorNoSize    = "geometry=unavailable: no fresh size and minimum"
)

func TestDirectorChecksSelectLivePlacementsInFleetOrder(t *testing.T) {
	conn, _ := directorTestRegistry(t)
	directorTestExec(t, conn, `
		INSERT INTO fleets(fleet_id, name, created_at, deleted_at) VALUES
			(9, 'later', '2026-01-01T00:00:00Z', NULL),
			(3, 'deleted', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z'),
			(4, 'inactive', '2026-01-01T00:00:00Z', NULL),
			(5, 'unplaced', '2026-01-01T00:00:00Z', NULL);
		INSERT INTO members(member_id, fleet_id, name, status, registered_at) VALUES
			(19, 9, 'Director', 'active', '2026-01-01T00:00:00Z'),
			(14, 4, 'Director', 'deregistered', '2026-01-01T00:00:00Z'),
			(15, 5, 'Director', 'active', '2026-01-01T00:00:00Z');
		UPDATE fleets SET director_member_id=fleet_id+10 WHERE fleet_id IN (4,5,9);
		INSERT INTO member_placements
			(member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent)
		VALUES (19,'session','@2','later',0,'left','%9','tmux','/private/stub','codex'),
		       (15,'session',NULL,NULL,0,'left',NULL,'tmux','/private/stub','codex');
	`)
	got, err := directorChecks(conn, "", false)
	want := []Check{
		{Name: "fleet.1.director.delivery", Status: "warn", Detail: "director=11 no live Director launch binding" + directorRecreate},
		{Name: "fleet.9.director.delivery", Status: "warn", Detail: "director=19 no live Director launch binding" + directorRecreate},
	}
	directorTestRows(t, got, err, want)
}

func TestDirectorChecksRejectMissingPlacementForActiveDirector(t *testing.T) {
	conn, _ := directorTestRegistry(t)
	directorTestExec(t, conn, "DELETE FROM member_placements WHERE member_id=11")
	got, err := directorChecks(conn, "", false)
	want := "fleet 1 has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
	if len(got) != 0 || err == nil || err.Error() != want {
		t.Fatalf("checks = %v, error = %v; want no rows and %q", got, err, want)
	}
}

func TestDirectorChecksRequireBindingToPlacementAndDatabase(t *testing.T) {
	for _, tc := range []struct{ name, sql string }{
		{"other pane", "UPDATE director_sessions SET mux_pane_id='%2'"},
		{"other server", "UPDATE director_sessions SET mux_server='/different/stub'"},
		{"same database file with different instance", "UPDATE director_sessions SET database_identity=json_set(database_identity,'$.instance_id','abcdef0123456789abcdef0123456789')"},
		{"other file instance", "UPDATE director_sessions SET database_identity=json_set(database_identity,'$.inode',0)"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, identity := directorTestRegistry(t)
			directorTestSession(t, conn, identity)
			directorTestExec(t, conn, tc.sql)
			got, err := directorChecksWith(conn, "", false, time.Now, func(int64, string) (bool, error) {
				t.Fatal("unbound session reached process inspection")
				return false, nil
			}, directorTestNoProbe(t))
			directorTestRows(t, got, err, []Check{
				directorTestRow("delivery", "warn", "no live Director launch binding"+directorRecreate),
			})
		})
	}
}

func TestDirectorChecksPreferLiveDeliveryAndRequireFreshGeometry(t *testing.T) {
	for _, tc := range []struct {
		name, update string
		age          time.Duration
		live         bool
		delivery     Check
		geometry     Check
	}{
		{
			name: "sample fallback at cutoff", age: 5 * time.Second,
			delivery: directorTestRow("delivery", "info",
				"held reason=waiting_for_clear message=7 last_uncertain=7 at="+directorTestStamp+" source=sampled"),
			geometry: directorTestRow("geometry", "warn",
				"rows=9 columns=80 below the codex minimum 10x80; Director notifications wait until the pane grows"),
		},
		{
			name: "post-probe cutoff exceeded", age: 5*time.Second + time.Nanosecond,
			delivery: directorTestRow("delivery", "warn", directorStale),
			geometry: directorTestRow("geometry", "info", directorNoSize),
		},
		{
			name: "future sample", age: -time.Nanosecond,
			delivery: directorTestRow("delivery", "warn", directorStale),
			geometry: directorTestRow("geometry", "info", directorNoSize),
		},
		{
			name:     "missing sample",
			update:   "UPDATE director_sessions SET observed_at=NULL, delivery_state=NULL, reason=NULL, message_id=NULL",
			delivery: directorTestRow("delivery", "warn", directorStale),
			geometry: directorTestRow("geometry", "info", directorNoSize),
		},
		{
			name: "live reply supersedes sample", live: true,
			update: "UPDATE director_sessions SET rows=30, columns=100",
			delivery: directorTestRow("delivery", "ok",
				"ready reason=ready last_uncertain=7 at="+directorTestStamp+" source=live"),
			geometry: directorTestRow("geometry", "ok", "rows=30 columns=100"),
		},
		{
			name: "live delivery with stale size and uncertainty", age: 6 * time.Second, live: true,
			delivery: directorTestRow("delivery", "ok", "ready reason=ready source=live"),
			geometry: directorTestRow("geometry", "info", directorNoSize),
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, identity := directorTestRegistry(t)
			directorTestSession(t, conn, identity)
			if tc.update != "" {
				directorTestExec(t, conn, tc.update)
			}
			sample := directorTestTime(t)
			now := sample.Add(5 * time.Second)
			live := directorTestLive(t)
			probe := func(request directorStatusIdentity) (directorDelivery, error) {
				directorTestCheckIdentity(t, request, identity)
				now = sample.Add(tc.age)
				if tc.live {
					return directorDelivery{State: "ready", Reason: "ready"}, nil
				}
				return directorDelivery{}, errors.New("status socket unavailable")
			}
			got, err := directorChecksWith(conn, "", false, func() time.Time { return now }, live, probe)
			directorTestRows(t, got, err, []Check{tc.delivery, tc.geometry})
		})
	}
}

func TestDirectorChecksDistinguishExitedAndUnverifiableProcesses(t *testing.T) {
	for _, tc := range []struct {
		name string
		err  error
		want []Check
	}{
		{"native exited", nil, []Check{directorTestRow("delivery", "warn", "Director launch process exited"+directorRecreate)}},
		{"native unknown", errors.New("native identity unavailable"), []Check{
			directorTestRow("delivery", "warn", "process unavailable: native identity unavailable"),
			directorTestRow("geometry", "info", "geometry=unavailable: process unavailable"),
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, identity := directorTestRegistry(t)
			directorTestSession(t, conn, identity)
			checkIdentity := directorTestLive(t)
			got, err := directorChecksWith(conn, "", false, time.Now, func(pid int64, start string) (bool, error) {
				checkIdentity(pid, start)
				if pid == 302 {
					return false, tc.err
				}
				return true, nil
			}, directorTestNoProbe(t))
			directorTestRows(t, got, err, tc.want)
		})
	}
}

func TestDirectorChecksKeepExceptionalDeliveryHints(t *testing.T) {
	t.Setenv("HOME", t.TempDir())
	for _, tc := range []struct {
		state, reason, source string
		explicit              bool
		recovery              string
	}{
		{"held", "accounting_pending", "sampled", false,
			"Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect {lookup} and the pane before submitting the draft or arranging a resend."},
		{"unavailable", "fenced", "live", true,
			"Inspect {lookup} and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend."},
	} {
		t.Run(tc.reason, func(t *testing.T) {
			conn, identity := directorTestRegistry(t)
			directorTestSession(t, conn, identity)
			url := "sqlite:///" + conn.Filename("main").Database()
			lookup := "cafleet message show 7 --json"
			if tc.explicit {
				lookup += " --database-url '" + url + "'"
			}
			probe := func(request directorStatusIdentity) (directorDelivery, error) {
				directorTestCheckIdentity(t, request, identity)
				if tc.source == "live" {
					id := int64(7)
					return directorDelivery{State: tc.state, Reason: tc.reason, MessageID: &id}, nil
				}
				return directorDelivery{}, errors.New("status socket unavailable")
			}
			if tc.source == "sampled" {
				directorTestExec(t, conn, "UPDATE director_sessions SET reason='accounting_pending'")
			}
			now := directorTestTime(t)
			got, err := directorChecksWith(conn, url, tc.explicit, func() time.Time { return now }, directorTestLive(t), probe)
			directorTestRows(t, got, err, []Check{
				directorTestRow("delivery", "warn", "reason="+tc.reason+" message=7 source="+tc.source+". "+strings.ReplaceAll(tc.recovery, "{lookup}", lookup)),
				directorTestRow("geometry", "warn", "rows=9 columns=80 below the codex minimum 10x80; Director notifications wait until the pane grows"),
			})
		})
	}
}

func TestDirectorChecksRejectInvalidSamplesBeforeProbing(t *testing.T) {
	for _, tc := range []struct{ name, sql, want string }{
		{"invalid observed timestamp", "UPDATE director_sessions SET observed_at='invalid'", "invalid stored value for director_sessions.observed_at: invalid"},
		{"state and reason disagree", "UPDATE director_sessions SET reason='fenced'", "invalid stored value for director_sessions.reason: fenced: Director delivery state and reason disagree"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, identity := directorTestRegistry(t)
			directorTestSession(t, conn, identity)
			directorTestExec(t, conn, tc.sql)
			got, err := directorChecksWith(conn, "", false, time.Now, directorTestLive(t), directorTestNoProbe(t))
			if len(got) != 0 || err == nil || err.Error() != tc.want {
				t.Fatalf("checks = %v, error = %v; want no rows and %q", got, err, tc.want)
			}
		})
	}
}

func directorTestRegistry(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "doctor inventory.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	directorTestExec(t, conn, `
		UPDATE runtime_database_identity SET instance_id='0123456789abcdef0123456789abcdef' WHERE singleton_id=1;
		INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'fleet','2026-01-01T00:00:00Z');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES(11,1,'Director','active','2026-01-01T00:00:00Z');
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_placements
			(member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent)
		VALUES(11,'session','@1','main',0,'left','%1','tmux','/private/stub','codex');
		INSERT INTO messages(message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
		VALUES(7,11,11,'2026-01-01T00:00:00Z','uncertain','2026-01-01T00:00:00Z','private message body');
	`)
	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(canonical)
	if err != nil {
		t.Fatal(err)
	}
	stat := info.Sys().(*syscall.Stat_t)
	identity, err := json.Marshal(map[string]any{
		"canonical_path": canonical, "device": uint64(stat.Dev), "inode": uint64(stat.Ino),
		"instance_id": "0123456789abcdef0123456789abcdef",
	})
	if err != nil {
		t.Fatal(err)
	}
	return conn, string(identity)
}

func directorTestSession(t *testing.T, conn *sqlite3.Conn, identity string) {
	t.Helper()
	stmt, _, err := conn.Prepare(`
		INSERT INTO director_sessions
			(session_id,runner_pid,runner_started_at,executable_identity,native_pid,native_started_at,database_identity,
			 coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id,fleet_id,observed_at,
			 rows,columns,min_rows,min_columns,delivery_state,reason,message_id,last_uncertain_at,last_uncertain_message_id)
		VALUES('0123456789abcdef0123456789abcdef',301,'runner-start','fixture-exe',302,'native-start',?,
			'codex','tmux','/private/stub','session','@1','%1',1,'2026-01-01T00:00:00Z',
			9,80,10,80,'held','waiting_for_clear',7,'2026-01-01T00:00:00Z',7)
	`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.BindText(1, identity); err != nil {
		t.Fatal(err)
	}
	if err := stmt.Exec(); err != nil {
		t.Fatal(err)
	}
}

func directorTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func directorTestTime(t *testing.T) time.Time {
	t.Helper()
	at, err := time.Parse(time.RFC3339Nano, directorTestStamp)
	if err != nil {
		t.Fatal(err)
	}
	return at
}

func directorTestLive(t *testing.T) func(int64, string) (bool, error) {
	t.Helper()
	return func(pid int64, start string) (bool, error) {
		t.Helper()
		if (pid != 301 || start != "runner-start") && (pid != 302 || start != "native-start") {
			t.Fatalf("unexpected process generation: pid=%d start=%q", pid, start)
		}
		return true, nil
	}
}

func directorTestCheckIdentity(t *testing.T, got directorStatusIdentity, raw string) {
	t.Helper()
	gotIdentity, err := storage.DecodeIdentity(got.DatabaseIdentity)
	if err != nil {
		t.Fatal(err)
	}
	wantIdentity, err := storage.DecodeIdentity(raw)
	if err != nil {
		t.Fatal(err)
	}
	if !gotIdentity.Same(wantIdentity) {
		t.Fatalf("probe database identity = %s; want %s", got.DatabaseIdentity, raw)
	}
	got.DatabaseIdentity = raw
	want := directorStatusIdentity{
		DatabaseIdentity: raw, SessionID: "0123456789abcdef0123456789abcdef",
		RunnerPID: 301, NativePID: 302, RunnerStartIdentity: "runner-start", NativeStartIdentity: "native-start",
		FleetID: 1, DirectorID: 11,
	}
	if got != want {
		t.Fatalf("status probe identity = %+v; want %+v", got, want)
	}
}

func directorTestNoProbe(t *testing.T) func(directorStatusIdentity) (directorDelivery, error) {
	t.Helper()
	return func(identity directorStatusIdentity) (directorDelivery, error) {
		t.Helper()
		t.Fatalf("unexpected status probe: %+v", identity)
		return directorDelivery{}, errors.New("unexpected status probe")
	}
}

func directorTestRow(kind, status, detail string) Check {
	return Check{Name: "fleet.1.director." + kind, Status: status, Detail: "director=11 " + detail}
}

func directorTestRows(t *testing.T, got []Check, err error, want []Check) {
	t.Helper()
	if err != nil || !slices.Equal(got, want) {
		t.Fatalf("checks = %#v, error = %v; want %#v", got, err, want)
	}
}

func directorChecks(conn *sqlite3.Conn, databaseURL string, explicit bool) ([]Check, error) {
	return directorChecksWith(conn, databaseURL, explicit, time.Now, directorProcessLive, control.ProbeStatus)
}

func directorChecksWith(
	conn *sqlite3.Conn, databaseURL string, explicit bool,
	now func() time.Time,
	live func(pid int64, startIdentity string) (bool, error),
	probe func(directorStatusIdentity) (directorDelivery, error),
) ([]Check, error) {
	panes, err := readDirectorPanes(conn)
	if err != nil {
		return nil, err
	}
	return directorRowsWith(panes, databaseURL, explicit, now, live, probe), nil
}
