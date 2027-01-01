package control

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
)

func TestProbeHealthExchangesHealthFrames(t *testing.T) {
	run, socket, _ := newHealthProbeFixture(t)
	child := healthFixtureChild(t, &run)
	listener := openClientTestSocket(t, socket, 0o600)
	response := healthReply(run, healthEmptyObservation, `{"state":"accounting_pending","message_id":37}`)
	peer := serveStatusTest(t, listener, healthProbeRequest(run), controlFixtureWire(string(response)), nil)
	result, err := ProbeHealth(run, time.Now().Add(time.Second))
	if peerErr := <-peer; peerErr != nil {
		t.Fatal(peerErr)
	}
	if err != nil {
		t.Fatal(err)
	}
	if result.Child == nil || result.Child.PID != child.Process.Pid || result.Observation == nil ||
		result.Observation.Eligibility != "composer_empty" || result.MessageDelivery == nil || result.MessageDelivery.MessageID != 37 {
		t.Fatalf("unexpected runner health %+v", result)
	}
}

func TestProbeHealthBoundsSilentPeerWithoutMutatingDatabase(t *testing.T) {
	run, socket, db := newHealthProbeFixture(t)
	healthFixtureChild(t, &run)
	listener := openClientTestSocket(t, socket, 0o600)
	before, err := os.ReadFile(db)
	if err != nil {
		t.Fatal(err)
	}
	release := make(chan struct{})
	defer close(release)
	peer := serveStatusTest(t, listener, healthProbeRequest(run), nil, release)
	started := time.Now()
	_, err = ProbeHealth(run, started.Add(80*time.Millisecond))
	if elapsed := time.Since(started); elapsed < 60*time.Millisecond || elapsed > 750*time.Millisecond {
		t.Errorf("silent peer consumed %v, want an 80 ms budget", elapsed)
	}
	if err == nil || err.Error() != "operation exceeded its deadline" {
		t.Errorf("silent peer error = %v, want deadline exceeded", err)
	}
	if peerErr := <-peer; peerErr != nil {
		t.Fatal(peerErr)
	}
	after, err := os.ReadFile(db)
	if err != nil || !bytes.Equal(before, after) {
		t.Fatalf("health probe changed database bytes: %v", err)
	}
	for _, suffix := range []string{"-wal", "-shm", "-journal"} {
		if _, err := os.Stat(db + suffix); !os.IsNotExist(err) {
			t.Errorf("health probe sidecar %s stat = %v, want absent", suffix, err)
		}
	}
}

func healthProbeRequest(run broker.RunRecord) string {
	return `{"kind":"health","protocol_version":3,"identity":` + healthIdentity(run) + `}`
}

func newHealthProbeFixture(t *testing.T) (broker.RunRecord, string, string) {
	t.Helper()
	base, err := filepath.EvalSymlinks(filepath.Dir(clientTestPath(t)))
	if err != nil {
		t.Fatal(err)
	}
	db := filepath.Join(base, "db")
	if applied, err := storage.Prepare(db); err != nil || !applied {
		t.Fatalf("initialize probe database = (%t, %v)", applied, err)
	}
	conn, err := storage.Invocation(db, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	const instance = "0123456789abcdef0123456789abcdef"
	update := conn.Exec("UPDATE runtime_database_identity SET instance_id='" + instance + "'")
	if err := conn.Close(); err != nil || update != nil {
		t.Fatalf("seed probe database identity: update %v, close %v", update, err)
	}
	info, err := os.Stat(db)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatalf("unexpected stat type %T", info.Sys())
	}
	run := healthFixtureRun(t)
	run.DatabaseIdentityJSON = fmt.Sprintf(`{"canonical_path":%q,"instance_id":%q,"device":%d,"inode":%d}`, db, instance, uint64(stat.Dev), uint64(stat.Ino))
	run.DatabaseIdentity, err = storage.DecodeIdentity(run.DatabaseIdentityJSON)
	if err != nil {
		t.Fatal(err)
	}
	paths, err := artifact.ForRun(run.DatabaseIdentity, run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	run.RuntimePath = filepath.Dir(paths.ControlSocket)
	if err := os.MkdirAll(run.RuntimePath, 0o700); err != nil {
		t.Fatal(err)
	}
	return run, paths.ControlSocket, db
}
