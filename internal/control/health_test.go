package control

import (
	"fmt"
	"strings"
	"testing"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
)

const healthFixtureDB = `{"canonical_path":"/private/fixture.db","instance_id":"0123456789abcdef0123456789abcdef","device":1,"inode":2}`

func TestDecodeHealthRejectsNoncanonicalWireFields(t *testing.T) {
	run := healthFixtureRun(t)
	good := healthReply(run, "null", "null")
	for _, tc := range []struct{ name, from, to, want string }{
		{"version must be an integer", `"protocol_version":3`, `"protocol_version":3.0`, "control frame requires integer protocol_version 3"},
		{"duplicate nested field", `"child":null`, `"child":null,"child":null`, "malformed or duplicate control JSON fields"},
		{"envelope has two variants", `,"result":`, `,"error":"other","result":`, "invalid control fields"},
		{"result must be object", string(good), `{"protocol_version":3,"result":["private wire value"]}`, "invalid runner health response"},
		{"missing identity", `"identity":` + healthIdentity(run) + ",", "", "invalid runner health response"},
		{"missing runner", `"runner":` + healthProcess(*run.RunnerPID, *run.RunnerStartIdentity) + ",", "", "invalid runner health response"},
		{"missing child", `"child":null,`, "", "invalid runner health response"},
		{"missing output sequence", `"output_seq":17,`, "", "invalid runner health response"},
		{"missing observation", `"observation":null,`, "", "invalid runner health response"},
		{"missing delivery", `,"message_delivery":null`, "", "invalid runner health response"},
		{"result field order", `"child":null,"output_seq":17`, `"output_seq":17,"child":null`, "invalid runner health response"},
		{"runner field order", healthProcess(*run.RunnerPID, *run.RunnerStartIdentity), fmt.Sprintf(`{"start_identity":%q,"pid":%d}`, *run.RunnerStartIdentity, *run.RunnerPID), "invalid runner health response"},
		{"runner PID type", fmt.Sprintf(`"pid":%d`, *run.RunnerPID), `"pid":"private wire value"`, "invalid runner health response"},
		{"output sequence unsigned", `"output_seq":17`, `"output_seq":-1`, "invalid runner health response"},
		{"extra database identity key", healthFixtureDB, strings.TrimSuffix(healthFixtureDB, "}") + `,"extra":0}`, "invalid runner health response"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			assertHealthError(t, replaceHealth(t, good, tc.from, tc.to), run, tc.want)
		})
	}
	assertHealthError(t, []byte(`{"protocol_version":3,"error":"runner unavailable"}`), run, "runner control: runner unavailable")
}

func healthFixtureRun(t *testing.T) broker.RunRecord {
	t.Helper()
	identity, err := storage.DecodeIdentity(healthFixtureDB)
	if err != nil {
		t.Fatal(err)
	}
	pid, generation := int64(101), "fixture"
	return broker.RunRecord{
		RunID: 7, FleetID: 4, MemberID: 9, DirectorMemberID: 14, LaunchNonce: strings.Repeat("a", 64),
		DatabaseIdentity: identity, DatabaseIdentityJSON: healthFixtureDB, OwnerEpoch: 2, Status: "prepared",
		OwnerKind: "runner", OwnerPID: pid, OwnerStartIdentity: generation, RunnerPID: &pid, RunnerStartIdentity: &generation,
	}
}

func healthIdentity(run broker.RunRecord) string {
	return fmt.Sprintf(`{"database_identity_json":%s,"fleet_id":%d,"member_id":%d,"director_member_id":%d,"run_id":%d,"owner_epoch":%d,"launch_nonce":%q}`,
		run.DatabaseIdentityJSON, run.FleetID, run.MemberID, run.DirectorMemberID, run.RunID, run.OwnerEpoch, run.LaunchNonce)
}

func healthProcess(pid int64, generation string) string {
	return fmt.Sprintf(`{"pid":%d,"start_identity":%q}`, pid, generation)
}

func healthReply(run broker.RunRecord, observation, delivery string) []byte {
	child := "null"
	if run.ChildPID != nil {
		child = healthProcess(*run.ChildPID, *run.ChildStartIdentity)
	}
	return fmt.Appendf(nil, `{"protocol_version":3,"result":{"identity":%s,"runner":%s,"child":%s,"output_seq":17,"observation":%s,"message_delivery":%s}}`,
		healthIdentity(run), healthProcess(*run.RunnerPID, *run.RunnerStartIdentity), child, observation, delivery)
}

func replaceHealth(t *testing.T, body []byte, from, to string) []byte {
	t.Helper()
	if strings.Count(string(body), from) != 1 {
		t.Fatalf("replace %q: expected one field in %s", from, body)
	}
	return []byte(strings.Replace(string(body), from, to, 1))
}

func assertHealthError(t *testing.T, body []byte, run broker.RunRecord, want string) {
	t.Helper()
	if _, err := DecodeHealth(body, run); err == nil || err.Error() != want {
		t.Fatalf("DecodeHealth(%s): error = %v, want %q", body, err, want)
	}
}
