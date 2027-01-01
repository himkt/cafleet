package control

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/host"
)

const (
	lifecycleTestDatabase = `{"canonical_path":"/private/db","instance_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","device":1,"inode":2}`
	lifecycleTestNonce    = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
	lifecycleTestRunner   = `{"pid":101,"start_identity":"runner-test"}`
	lifecycleTestChild    = `{"pid":102,"start_identity":"child-test"}`
)

func TestLifecycleControlClientExchangesRustFrames(t *testing.T) {
	path := clientTestPath(t)
	listener := openClientTestSocket(t, path, 0o600)
	original, running := lifecycleTestIdentity(1), lifecycleTestIdentity(2)
	originalWire, runningWire := lifecycleTestIdentityJSON(1), lifecycleTestIdentityJSON(2)
	deadline := time.Now().Add(2 * time.Second)
	client, err := ConnectStarting(path, deadline)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	peer := acceptClientTestSocket(t, listener)
	defer peer.Close()
	steps := []lifecycleTestExchange{
		{lifecycleTestRequest("prepare", originalWire, `,"remaining_ms":7600`), lifecycleTestReply(`{"identity":` + runningWire + `,"runner":` + lifecycleTestRunner + `}`)},
		{lifecycleTestRequest("start", runningWire, `,"pane_id":"%12"`), lifecycleTestReply(`{"identity":` + runningWire + `,"runner":` + lifecycleTestRunner + `,"child":` + lifecycleTestChild + `}`)},
	}
	observed := serveLifecycleTest(t, peer, steps)
	prepared, err := client.Prepare(original, 7600, deadline)
	if err != nil {
		t.Fatal(err)
	}
	assertLifecycleTestIdentity(t, prepared.Identity, running)
	runner := host.ProcessIdentity{PID: 101, StartIdentity: "runner-test"}
	if prepared.Runner != runner {
		t.Fatalf("prepared runner = %+v, want %+v", prepared.Runner, runner)
	}
	started, err := client.Start(prepared.Identity, "%12", deadline)
	if err != nil {
		t.Fatal(err)
	}
	assertLifecycleTestIdentity(t, started.Identity, running)
	child := host.ProcessIdentity{PID: 102, StartIdentity: "child-test"}
	if started.Runner != runner || started.Child != child {
		t.Fatalf("started processes = %+v and %+v, want %+v and %+v", started.Runner, started.Child, runner, child)
	}
	if err := <-observed; err != nil {
		t.Fatal(err)
	}

	shutdownClient, err := Connect(path, deadline)
	if err != nil {
		t.Fatal(err)
	}
	defer shutdownClient.Close()
	shutdownPeer := acceptClientTestSocket(t, listener)
	defer shutdownPeer.Close()
	observed = serveLifecycleTest(t, shutdownPeer, []lifecycleTestExchange{
		{lifecycleTestRequest("shutdown", runningWire, ""), lifecycleTestReply(`{"native_exit":{"Signal":9},"cleanup_state":"incomplete","diagnostics":["display truncated: 13 undelivered bytes"]}`)},
	})
	shutdown, err := shutdownClient.Shutdown(running, deadline)
	if err != nil {
		t.Fatal(err)
	}
	if shutdown.NativeExit == nil || *shutdown.NativeExit != (LifecycleExit{Kind: "Signal", Value: 9}) ||
		shutdown.CleanupState != "incomplete" || !slices.Equal(shutdown.Diagnostics, []string{"display truncated: 13 undelivered bytes"}) {
		t.Fatalf("shutdown outcome = %+v, exit = %v", shutdown, shutdown.NativeExit)
	}
	if err := <-observed; err != nil {
		t.Fatal(err)
	}
}

func TestLifecycleControlDecodesExactRequestVariant(t *testing.T) {
	identity := lifecycleTestIdentityJSON(1)
	for _, tc := range []struct{ kind, fields string }{
		{"prepare", `,"remaining_ms":7600`},
		{"start", `,"pane_id":"%12"`},
		{"shutdown", ""},
	} {
		got, err := DecodeLifecycleRequest([]byte(lifecycleTestRequest(tc.kind, identity, tc.fields)))
		if err != nil || got.Kind != tc.kind {
			t.Fatalf("%s decoded as %+v, error %v", tc.kind, got, err)
		}
		assertLifecycleTestIdentity(t, got.Identity, lifecycleTestIdentity(1))
		if tc.kind == "prepare" && (got.RemainingMS == nil || *got.RemainingMS != 7600 || got.PaneID != nil) ||
			tc.kind == "start" && (got.PaneID == nil || *got.PaneID != "%12" || got.RemainingMS != nil) ||
			tc.kind == "shutdown" && (got.RemainingMS != nil || got.PaneID != nil) {
			t.Fatalf("%s variant fields decoded to %+v", tc.kind, got)
		}
	}
	for _, tc := range []struct{ name, body string }{
		{"missing kind", `{"protocol_version":3,"identity":` + identity + `}`},
		{"unknown kind", lifecycleTestRequest("resume", identity, "")},
		{"missing prepare budget", lifecycleTestRequest("prepare", identity, "")},
		{"negative prepare budget", lifecycleTestRequest("prepare", identity, `,"remaining_ms":-1`)},
		{"float prepare budget", lifecycleTestRequest("prepare", identity, `,"remaining_ms":7600.0`)},
		{"null pane", lifecycleTestRequest("start", identity, `,"pane_id":null`)},
		{"start field on shutdown", lifecycleTestRequest("shutdown", identity, `,"pane_id":"%12"`)},
		{"extra control identity field", lifecycleTestRequest("shutdown", `{"unknown":0,`+identity[1:], "")},
		{"duplicate nested field", lifecycleTestRequest("shutdown", strings.Replace(identity, `"run_id":7`, `"run_id":7,"run_id":7`, 1), "")},
		{"wrong protocol version", strings.Replace(lifecycleTestRequest("shutdown", identity, ""), `"protocol_version":3`, `"protocol_version":3.0`, 1)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if request, err := DecodeLifecycleRequest([]byte(tc.body)); err == nil || request.Kind != "" {
				t.Fatalf("invalid input classified as %+v, error %v", request, err)
			}
		})
	}
}

func TestLifecycleControlRejectsMalformedTypedReplies(t *testing.T) {
	identity := lifecycleTestIdentity(2)
	id := lifecycleTestIdentityJSON(2)
	prepared := `{"identity":` + id + `,"runner":` + lifecycleTestRunner + `}`
	started := `{"identity":` + id + `,"runner":` + lifecycleTestRunner + `,"child":` + lifecycleTestChild + `}`
	for _, tc := range []struct{ name, operation, reply, message string }{
		{"runner error", "prepare", frameRustErrorBody, "runner control: failed"},
		{"result and error together", "prepare", `{"protocol_version":3,"result":` + prepared + `,"error":"failed"}`, ""},
		{"missing runner generation", "prepare", lifecycleTestReply(`{"identity":` + id + `,"runner":{"pid":101}}`), ""},
		{"duplicate runner generation", "prepare", lifecycleTestReply(strings.Replace(prepared, `"start_identity":"runner-test"`, `"start_identity":"runner-test","start_identity":"runner-test"`, 1)), ""},
		{"float runner PID", "prepare", lifecycleTestReply(strings.Replace(prepared, `"pid":101`, `"pid":101.0`, 1)), ""},
		{"extra prepared field", "prepare", lifecycleTestReply(`{"extra":false,` + prepared[1:]), ""},
		{"missing child", "start", lifecycleTestReply(prepared), ""},
		{"missing identity value", "start", lifecycleTestReply(strings.Replace(started, `"owner_epoch":2,`, "", 1)), ""},
		{"shutdown runner error", "shutdown", frameRustErrorBody, "runner control: failed"},
		{"missing explicit native exit", "shutdown", lifecycleTestReply(`{"cleanup_state":"complete","diagnostics":[]}`), ""},
		{"multiple native exit variants", "shutdown", lifecycleTestReply(`{"native_exit":{"Code":7,"Signal":9},"cleanup_state":"incomplete","diagnostics":[]}`), ""},
		{"noninteger native exit", "shutdown", lifecycleTestReply(`{"native_exit":{"Code":7.0},"cleanup_state":"complete","diagnostics":[]}`), ""},
		{"unknown cleanup state", "shutdown", lifecycleTestReply(`{"native_exit":null,"cleanup_state":"pending","diagnostics":[]}`), ""},
		{"null diagnostics", "shutdown", lifecycleTestReply(`{"native_exit":null,"cleanup_state":"incomplete","diagnostics":null}`), ""},
		{"wrong diagnostic type", "shutdown", lifecycleTestReply(`{"native_exit":null,"cleanup_state":"incomplete","diagnostics":[9]}`), ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fields := ""
			switch tc.operation {
			case "prepare":
				fields = `,"remaining_ms":7600`
			case "start":
				fields = `,"pane_id":"%12"`
			}
			client, observed := lifecycleTestOneReply(t, lifecycleTestRequest(tc.operation, id, fields), tc.reply)
			deadline := time.Now().Add(time.Second)
			var err error
			switch tc.operation {
			case "prepare":
				_, err = client.Prepare(identity, 7600, deadline)
			case "start":
				_, err = client.Start(identity, "%12", deadline)
			case "shutdown":
				_, err = client.Shutdown(identity, deadline)
			}
			if peerErr := <-observed; peerErr != nil {
				t.Fatal(peerErr)
			}
			if err == nil || (tc.message != "" && err.Error() != tc.message) {
				t.Fatalf("reply error = %v, want rejection %q", err, tc.message)
			}
			if tc.operation == "shutdown" {
				wantOutcomeError := tc.reply != frameRustErrorBody
				if errors.Is(err, ErrShutdownReply) != wantOutcomeError {
					t.Fatalf("errors.Is(%v, ErrShutdownReply) = %t, want %t", err, !wantOutcomeError, wantOutcomeError)
				}
			}
		})
	}
}

func TestLifecycleControlAcceptsExplicitNullExitAndEmptyDiagnostics(t *testing.T) {
	for _, tc := range []struct {
		name, wire string
		exit       *LifecycleExit
	}{
		{"absent exit", "null", nil},
		{"native code", `{"Code":7}`, &LifecycleExit{Kind: "Code", Value: 7}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			client, observed := lifecycleTestOneReply(t, lifecycleTestRequest("shutdown", lifecycleTestIdentityJSON(2), ""),
				lifecycleTestReply(`{"native_exit":`+tc.wire+`,"cleanup_state":"complete","diagnostics":[]}`))
			got, err := client.Shutdown(lifecycleTestIdentity(2), time.Now().Add(time.Second))
			if err != nil || got.CleanupState != "complete" || got.Diagnostics == nil || len(got.Diagnostics) != 0 ||
				(tc.exit == nil && got.NativeExit != nil) || (tc.exit != nil && (got.NativeExit == nil || *got.NativeExit != *tc.exit)) {
				t.Fatalf("shutdown with empty diagnostics = %+v, error %v", got, err)
			}
			if err := <-observed; err != nil {
				t.Fatal(err)
			}
		})
	}
}

type lifecycleTestExchange struct{ request, reply string }

func lifecycleTestOneReply(t *testing.T, request, reply string) (*Client, <-chan error) {
	t.Helper()
	path := clientTestPath(t)
	listener := openClientTestSocket(t, path, 0o600)
	client, err := Connect(path, time.Now().Add(time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { client.Close() })
	peer := acceptClientTestSocket(t, listener)
	t.Cleanup(func() { peer.Close() })
	return client, serveLifecycleTest(t, peer, []lifecycleTestExchange{{request, reply}})
}

func serveLifecycleTest(t *testing.T, peer *net.UnixConn, exchanges []lifecycleTestExchange) <-chan error {
	t.Helper()
	if err := peer.SetDeadline(time.Now().Add(2 * time.Second)); err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		defer peer.Close()
		for _, exchange := range exchanges {
			want := controlFixtureWire(exchange.request)
			got := make([]byte, len(want))
			if _, err := io.ReadFull(peer, got); err != nil {
				done <- err
				return
			}
			if string(got) != string(want) {
				done <- fmt.Errorf("lifecycle request = %q, want %q", got, want)
				return
			}
			if _, err := peer.Write(controlFixtureWire(exchange.reply)); err != nil {
				done <- err
				return
			}
		}
		done <- nil
	}()
	return done
}

func lifecycleTestIdentity(epoch int64) artifact.ControlIdentity {
	return artifact.ControlIdentity{
		DatabaseIdentityJSON: json.RawMessage(lifecycleTestDatabase), FleetID: 2, MemberID: 3,
		DirectorMemberID: 1, RunID: 7, OwnerEpoch: epoch, LaunchNonce: lifecycleTestNonce,
	}
}

func lifecycleTestIdentityJSON(epoch int64) string {
	return fmt.Sprintf(`{"database_identity_json":%s,"fleet_id":2,"member_id":3,"director_member_id":1,"run_id":7,"owner_epoch":%d,"launch_nonce":%q}`,
		lifecycleTestDatabase, epoch, lifecycleTestNonce)
}

func lifecycleTestRequest(kind, identity, fields string) string {
	return fmt.Sprintf(`{"kind":%q,"protocol_version":3,"identity":%s%s}`, kind, identity, fields)
}

func lifecycleTestReply(result string) string {
	return `{"protocol_version":3,"result":` + result + `}`
}

func assertLifecycleTestIdentity(t *testing.T, got, want artifact.ControlIdentity) {
	t.Helper()
	if !got.Same(want) {
		t.Fatalf("lifecycle identity = %+v, want %+v", got, want)
	}
}
