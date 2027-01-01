package control

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/storage"
)

type statusTestFixture struct {
	identity  StatusIdentity
	raw       string
	path      string
	namespace artifact.Namespace
}

func TestProbeStatusUsesLengthPrefixedFramingAndValidatesDelivery(t *testing.T) {
	for _, tc := range []struct {
		state, reason, message string
		id                     int64
	}{
		{"ready", "ready", "null", 0},
		{"held", "pane_busy", "null", 0},
		{"held", "accounting_pending", "17", 17},
		{"unavailable", "fenced", "18", 18},
	} {
		t.Run(tc.reason, func(t *testing.T) {
			fixture := newStatusTestFixture(t)
			listener := openClientTestSocket(t, fixture.path, 0o600)
			reply := fixture.reply(tc.state, tc.reason, tc.message)
			peer := serveStatusTest(t, listener, fixture.request(), controlFixtureWire(reply), nil)
			delivery, err := ProbeStatus(fixture.identity)
			if err != nil {
				t.Error(err)
			}
			if peerErr := <-peer; peerErr != nil {
				t.Fatal(peerErr)
			}
			if delivery.State != tc.state || delivery.Reason != tc.reason ||
				(tc.id == 0 && delivery.MessageID != nil) || (tc.id > 0 && (delivery.MessageID == nil || *delivery.MessageID != tc.id)) {
				t.Fatalf("delivery = %+v, want (%s, %s, %s)", delivery, tc.state, tc.reason, tc.message)
			}
		})
	}
}

func TestProbeStatusRejectsInvalidReplies(t *testing.T) {
	fixture := newStatusTestFixture(t)
	valid := fixture.reply("ready", "ready", "null")
	for _, tc := range []struct{ name, body, errorText string }{
		{"different session", strings.Replace(valid, `"session_id":"session-test"`, `"session_id":"replaced"`, 1), "Director status reply identity mismatch"},
		{"different database identity", strings.Replace(valid, `"instance_id":"bbbb`, `"instance_id":"cbbb`, 1), "Director status reply identity mismatch"},
		{"different operation", strings.Replace(valid, "message_delivery_status", "health", 1), ""},
		{"duplicate nested key", strings.Replace(valid, `"fleet_id":7`, `"fleet_id":7,"fleet_id":7`, 1), "malformed or duplicate control JSON fields"},
		{"missing nullable message ID", strings.TrimSuffix(valid, `,"message_id":null}`) + `}`, ""},
		{"unexpected protocol version", strings.TrimSuffix(valid, `}`) + `,"protocol_version":3}`, ""},
		{"non-integer message ID", fixture.reply("held", "accounting_pending", "17.0"), ""},
		{"exceptional state mismatch", fixture.reply("unavailable", "accounting_pending", "17"), "Director delivery state and reason disagree"},
		{"nonpositive exceptional ID", fixture.reply("unavailable", "fenced", "0"), "exceptional Director delivery requires a positive message ID"},
		{"inconsistent regular state", fixture.reply("held", "ready", "null"), "invalid Director delivery state and reason"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			listener := openClientTestSocket(t, fixture.path, 0o600)
			defer listener.Close()
			peer := serveStatusTest(t, listener, fixture.request(), controlFixtureWire(tc.body), nil)
			delivery, err := ProbeStatus(fixture.identity)
			if peerErr := <-peer; peerErr != nil {
				t.Fatal(peerErr)
			}
			if err == nil || (tc.errorText != "" && err.Error() != tc.errorText) || delivery != (DirectorDelivery{}) {
				t.Fatalf("malformed reply returned delivery %+v, error %v, want rejection %q", delivery, err, tc.errorText)
			}
		})
	}
}

func TestProbeStatusRequiresPrivateNamespaceAndSocket(t *testing.T) {
	fixture := newStatusTestFixture(t)
	listener := openClientTestSocket(t, fixture.path, 0o644)
	_, err := ProbeStatus(fixture.identity)
	assertControlError(t, err, clientPrivateError)
	if err := os.Chmod(fixture.path, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(fixture.namespace.NamespaceManifest, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := ProbeStatus(fixture.identity); err == nil {
		t.Fatal("accepted a namespace with a nonprivate identity manifest")
	}
	if err := listener.SetDeadline(time.Now().Add(25 * time.Millisecond)); err != nil {
		t.Fatal(err)
	}
	peer, err := listener.AcceptUnix()
	if peer != nil {
		peer.Close()
		t.Fatal("invalid namespace or socket mode reached the listener")
	}
	if !errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("listener error = %v, want accept deadline", err)
	}
}

func TestProbeStatusRejectsOversizeHeaderAndBoundsAStalledPeer(t *testing.T) {
	for _, tc := range []struct {
		name, errorText string
		wire            []byte
	}{
		{"oversize header", "control frame exceeds size limit", binary.BigEndian.AppendUint32(nil, 8193)},
		{"partial header", clientDeadlineError, []byte{0, 0}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newStatusTestFixture(t)
			listener := openClientTestSocket(t, fixture.path, 0o600)
			release := make(chan struct{})
			defer close(release)
			peer := serveStatusTest(t, listener, fixture.request(), tc.wire, release)
			started := time.Now()
			delivery, err := ProbeStatus(fixture.identity)
			elapsed := time.Since(started)
			assertControlError(t, err, tc.errorText)
			if delivery != (DirectorDelivery{}) {
				t.Fatalf("invalid frame returned delivery %+v", delivery)
			}
			if tc.name == "partial header" && (elapsed < 125*time.Millisecond || elapsed > 500*time.Millisecond) {
				t.Fatalf("stalled peer consumed %v, want one 150 ms budget", elapsed)
			}
			if peerErr := <-peer; peerErr != nil {
				t.Fatal(peerErr)
			}
		})
	}
}

func newStatusTestFixture(t *testing.T) statusTestFixture {
	t.Helper()
	base, err := filepath.EvalSymlinks(filepath.Dir(clientTestPath(t)))
	if err != nil {
		t.Fatal(err)
	}
	database := filepath.Join(base, "db")
	if err := os.WriteFile(database, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(database)
	if err != nil {
		t.Fatal(err)
	}
	stat := info.Sys().(*syscall.Stat_t)
	raw := fmt.Sprintf(`{"canonical_path":%q,"device":%d,"inode":%d,"instance_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}`, database, stat.Dev, stat.Ino)
	identity, err := storage.DecodeIdentity(raw)
	if err != nil {
		t.Fatal(err)
	}
	namespace, err := artifact.ForDatabase(identity)
	if err != nil {
		t.Fatal(err)
	}
	if err := namespace.Initialize(identity); err != nil {
		t.Fatal(err)
	}
	const fleet = 7
	return statusTestFixture{
		identity: StatusIdentity{
			DatabaseIdentity: raw, SessionID: "session-test", RunnerPID: 101, NativePID: 102,
			RunnerStartIdentity: "runner-test", NativeStartIdentity: "native-test", FleetID: fleet, DirectorID: 8,
		},
		raw:       fmt.Sprintf(`{"database_identity":%s,"session_id":"session-test","runner_pid":101,"runner_start_identity":"runner-test","native_pid":102,"native_start_identity":"native-test","fleet_id":7,"director_id":8}`, raw),
		path:      filepath.Join(namespace.NamespaceDir, fmt.Sprintf("d-%d.sock", fleet)),
		namespace: namespace,
	}
}

func (fixture statusTestFixture) request() string {
	return `{"op":"message_delivery_status","identity":` + fixture.raw + `}`
}

func (fixture statusTestFixture) reply(state, reason, message string) string {
	return fmt.Sprintf(`{"op":"message_delivery_status","identity":%s,"delivery_state":%q,"reason":%q,"message_id":%s}`, fixture.raw, state, reason, message)
}

func serveStatusTest(t *testing.T, listener *net.UnixListener, expected string, wire []byte, holdOpen <-chan struct{}) <-chan error {
	t.Helper()
	deadline := time.Now().Add(time.Second)
	if err := listener.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		conn, err := listener.AcceptUnix()
		if err != nil {
			done <- err
			return
		}
		defer conn.Close()
		if err := conn.SetDeadline(deadline); err != nil {
			done <- err
			return
		}
		want := controlFixtureWire(expected)
		got := make([]byte, len(want))
		if _, err := io.ReadFull(conn, got); err != nil {
			done <- err
			return
		}
		if string(got) != string(want) {
			done <- fmt.Errorf("status request = %q, want %q", got, want)
			return
		}
		_, err = conn.Write(wire)
		done <- err
		if holdOpen != nil {
			select {
			case <-holdOpen:
			case <-time.After(time.Until(deadline)):
			}
		}
	}()
	return done
}
