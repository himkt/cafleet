//go:build darwin || linux

package director

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestDirectorStatusEndpointOwnsPrivateSocket(t *testing.T) {
	fixture := newStatusServerFixture(t)
	endpoint := fixture.bind(t)
	assertStatusServerMode(t, fixture.namespace.NamespaceDir, os.ModeDir|0o700)
	assertStatusServerMode(t, fixture.namespace.NamespaceManifest, 0o600)
	original := assertStatusServerMode(t, fixture.path, os.ModeSocket|0o600)
	if duplicate, err := BindStatusEndpoint(fixture.identity); err == nil {
		duplicate.Close()
		t.Fatal("duplicate bind succeeded")
	}
	if current := assertStatusServerMode(t, fixture.path, os.ModeSocket|0o600); !os.SameFile(current, original) {
		t.Fatal("duplicate bind replaced the incumbent")
	}

	pending := fixture.peer(t, []byte{0, 0})
	endpoint.Service(time.Now(), func() control.DirectorDelivery {
		t.Fatal("partial request sampled live status")
		return control.DirectorDelivery{}
	})
	if err := os.Rename(fixture.path, fixture.path+".old"); err != nil {
		t.Fatal(err)
	}
	replacement := fixture.bind(t)
	replacementInfo := assertStatusServerMode(t, fixture.path, os.ModeSocket|0o600)
	if err := endpoint.Close(); err != nil {
		t.Fatal(err)
	}
	assertStatusServerClosed(t, pending)
	if got := assertStatusServerMode(t, fixture.path, os.ModeSocket|0o600); !os.SameFile(got, replacementInfo) {
		t.Fatal("closing the previous endpoint replaced its successor")
	}
	if err := replacement.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Lstat(fixture.path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("owned socket after close: %v, want removal", err)
	}

	if err := os.Chmod(fixture.namespace.NamespaceManifest, 0o644); err != nil {
		t.Fatal(err)
	}
	if endpoint, err := BindStatusEndpoint(fixture.identity); err == nil {
		endpoint.Close()
		t.Fatal("bind accepted a nonprivate namespace manifest")
	}
	if _, err := os.Lstat(fixture.path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("socket in rejected namespace: %v, want removal", err)
	}
}

func TestDirectorStatusEndpointCapturesTypedLiveStatusDuringContention(t *testing.T) {
	fixture := newStatusServerFixture(t)
	conn := sessionTestOpen(t, fixture.databasePath)
	sessionTestExec(t, conn, "PRAGMA journal_mode=DELETE")
	const sessions = "SELECT count(*) FROM director_sessions"
	before := sessionTestScalar(t, conn, sessions)
	lock := sessionTestOpen(t, fixture.databasePath)
	sessionTestExec(t, lock, "BEGIN EXCLUSIVE")
	if err := conn.Exec("PRAGMA busy_timeout=0"); err != nil {
		t.Fatal(err)
	}
	if err := conn.Exec(sessions); !errors.Is(err, sqlite3.BUSY) {
		t.Fatalf("session read with exclusive lock: %v, want SQLITE_BUSY", err)
	}

	endpoint := fixture.bind(t)
	now := time.Now()
	first := fixture.peer(t, statusServerFrame(fixture.request))
	messageID := int64(87)
	current := control.DirectorDelivery{State: "held", Reason: "accounting_pending", MessageID: &messageID}
	sample := func() control.DirectorDelivery { return current }
	endpoint.Service(now, sample)
	current = control.DirectorDelivery{State: "ready", Reason: "ready"}
	second := fixture.peer(t, statusServerFrame(fixture.request))
	endpoint.Service(now, sample)
	endpoint.Service(now, sample)

	fixture.assertReply(t, first, "held", "accounting_pending", "87")
	fixture.assertReply(t, second, "ready", "ready", "null")
	sessionTestExec(t, lock, "ROLLBACK")
	if after := sessionTestScalar(t, conn, sessions); after != before {
		t.Fatalf("session count after status probes = %q, want %q", after, before)
	}
}

func TestDirectorStatusEndpointRejectsInvalidRequestsBeforeSampling(t *testing.T) {
	fixture := newStatusServerFixture(t)
	endpoint := fixture.bind(t)
	good := statusServerFrame(fixture.request)
	for _, tc := range []struct {
		name string
		wire []byte
	}{
		{"stale native generation", statusServerFrame(strings.Replace(fixture.request, "native-test", "stale-native", 1))},
		{"stale runner generation", statusServerFrame(strings.Replace(fixture.request, "runner-test", "stale-runner", 1))},
		{"different session", statusServerFrame(strings.Replace(fixture.request, "session-test", "stale-session", 1))},
		{"duplicate nested identity field", statusServerFrame(strings.Replace(fixture.request, `"fleet_id":7`, `"fleet_id":7,"fleet_id":7`, 1))},
		{"multiple requests", append(append([]byte(nil), good...), good...)},
		{"oversize header", binary.BigEndian.AppendUint32(nil, 8193)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			peer := fixture.peer(t, tc.wire)
			now := time.Now()
			for range 3 {
				endpoint.Service(now, func() control.DirectorDelivery {
					t.Fatal("rejected request sampled live status")
					return control.DirectorDelivery{}
				})
			}
			assertStatusServerClosed(t, peer)
		})
	}
}

func TestDirectorStatusEndpointBoundsPartialPeersAndExpiresAtDeadline(t *testing.T) {
	fixture := newStatusServerFixture(t)
	endpoint := fixture.bind(t)
	start := time.Now()
	sample := func() control.DirectorDelivery {
		return control.DirectorDelivery{State: "unavailable", Reason: "storage_unavailable"}
	}
	partial := fixture.peer(t, []byte{0, 0})
	endpoint.Service(start, sample)
	valid := fixture.peer(t, statusServerFrame(fixture.request))
	endpoint.Service(start, sample)
	endpoint.Service(start, sample)
	fixture.assertReply(t, valid, "unavailable", "storage_unavailable", "null")

	stalled := []*net.UnixConn{partial}
	for range 3 {
		stalled = append(stalled, fixture.peer(t, []byte{0, 0}))
		endpoint.Service(start, sample)
	}
	overflow := fixture.peer(t, statusServerFrame(fixture.request))
	endpoint.Service(start.Add(99*time.Millisecond), sample)
	assertStatusServerClosed(t, overflow)

	afterExpiry := fixture.peer(t, statusServerFrame(fixture.request))
	deadline := start.Add(100 * time.Millisecond)
	endpoint.Service(deadline, sample)
	endpoint.Service(deadline, sample)
	for _, peer := range stalled {
		assertStatusServerClosed(t, peer)
	}
	fixture.assertReply(t, afterExpiry, "unavailable", "storage_unavailable", "null")
}

type statusServerFixture struct {
	identity     control.StatusIdentity
	namespace    artifact.Namespace
	databasePath string
	path         string
	wireIdentity string
	request      string
}

func newStatusServerFixture(t *testing.T) statusServerFixture {
	t.Helper()
	base, err := os.MkdirTemp("/tmp", "cfds-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(base); err != nil {
			t.Error(err)
		}
	})
	databasePath := filepath.Join(base, "db")
	if _, err := storage.Prepare(databasePath); err != nil {
		t.Fatal(err)
	}
	conn := sessionTestOpen(t, databasePath)
	database, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	canonical, err := database.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	namespace, err := artifact.ForDatabase(database)
	if err != nil {
		t.Fatal(err)
	}
	wireIdentity := fmt.Sprintf(`{"database_identity":%s,"session_id":"session-test","runner_pid":101,"runner_start_identity":"runner-test","native_pid":102,"native_start_identity":"native-test","fleet_id":7,"director_id":8}`, canonical)
	return statusServerFixture{
		identity: control.StatusIdentity{
			DatabaseIdentity: string(canonical), SessionID: "session-test", RunnerPID: 101, NativePID: 102,
			RunnerStartIdentity: "runner-test", NativeStartIdentity: "native-test", FleetID: 7, DirectorID: 8,
		},
		namespace: namespace, databasePath: databasePath, path: filepath.Join(namespace.NamespaceDir, "d-7.sock"),
		wireIdentity: wireIdentity, request: `{"op":"message_delivery_status","identity":` + wireIdentity + "}",
	}
}

func (fixture statusServerFixture) bind(t *testing.T) *StatusEndpoint {
	t.Helper()
	endpoint, err := BindStatusEndpoint(fixture.identity)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { endpoint.Close() })
	return endpoint
}

func (fixture statusServerFixture) peer(t *testing.T, wire []byte) *net.UnixConn {
	t.Helper()
	conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: fixture.path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	if err := conn.SetDeadline(time.Now().Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	if n, err := conn.Write(wire); err != nil || n != len(wire) {
		t.Fatalf("write %d status request bytes: got %d, %v", len(wire), n, err)
	}
	return conn
}

func statusServerFrame(body string) []byte {
	return append(binary.BigEndian.AppendUint32(nil, uint32(len(body))), body...)
}

func (fixture statusServerFixture) assertReply(t *testing.T, peer *net.UnixConn, state, reason, id string) {
	t.Helper()
	var header [4]byte
	if _, err := io.ReadFull(peer, header[:]); err != nil {
		t.Fatal(err)
	}
	size := binary.BigEndian.Uint32(header[:])
	if size == 0 || size > 8192 {
		t.Fatalf("status reply length = %d, want 1 through 8192", size)
	}
	body := make([]byte, size)
	if _, err := io.ReadFull(peer, body); err != nil {
		t.Fatal(err)
	}
	var got, want map[string]any
	if err := json.Unmarshal(body, &got); err != nil {
		t.Fatal(err)
	}
	expected := fmt.Sprintf(`{"op":"message_delivery_status","identity":%s,"delivery_state":%q,"reason":%q,"message_id":%s}`, fixture.wireIdentity, state, reason, id)
	if err := json.Unmarshal([]byte(expected), &want); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("status reply = %s, want %s", body, expected)
	}
	assertStatusServerClosed(t, peer)
}

func assertStatusServerClosed(t *testing.T, peer *net.UnixConn) {
	t.Helper()
	var extra [1]byte
	if n, err := peer.Read(extra[:]); n != 0 || (!errors.Is(err, io.EOF) && !errors.Is(err, syscall.ECONNRESET)) {
		t.Fatalf("status peer read = %d bytes, %v, want closed", n, err)
	}
}

func assertStatusServerMode(t *testing.T, path string, want os.FileMode) os.FileInfo {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode() != want || info.Sys().(*syscall.Stat_t).Uid != uint32(os.Geteuid()) {
		t.Fatalf("%s mode = %v, owner = %d, want %v and effective UID", path, info.Mode(), info.Sys().(*syscall.Stat_t).Uid, want)
	}
	return info
}
