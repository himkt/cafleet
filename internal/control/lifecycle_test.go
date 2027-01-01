package control

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/himkt/cafleet/internal/artifact"
)

const (
	lifecycleTestDatabase = `{"canonical_path":"/private/db","instance_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","device":1,"inode":2}`
	lifecycleTestNonce    = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
)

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

func assertLifecycleTestIdentity(t *testing.T, got, want artifact.ControlIdentity) {
	t.Helper()
	if !got.Same(want) {
		t.Fatalf("lifecycle identity = %+v, want %+v", got, want)
	}
}
