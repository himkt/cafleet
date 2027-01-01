package control

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
)

const healthFixtureDB = `{"canonical_path":"/private/fixture.db","instance_id":"0123456789abcdef0123456789abcdef","device":1,"inode":2}`
const healthEmptyObservation = `{"visibility":"not_visible","eligibility":"composer_empty","degraded":false,"diagnostic":null,"writer_diagnostic":null,"pending_count":0,"gap_count":0,"gap_open_since":null,"geometry":null}`
const healthGapObservation = `{"visibility":"unknown","eligibility":"hold:gap","degraded":true,"diagnostic":"sink_unavailable","writer_diagnostic":"database is locked","pending_count":1,"gap_count":1,"gap_open_since":"2027-01-01T00:00:00.000000+00:00","geometry":{"rows":12,"columns":80,"min_rows":24,"min_columns":80,"below_minimum":true}}`

func TestDecodeHealthAcceptsPreparedAndStartedObservations(t *testing.T) {
	run := healthFixtureRun(t)
	beforeSpawn, err := DecodeHealth(healthReply(run, "null", "null"), run)
	if err != nil {
		t.Fatal(err)
	}
	if beforeSpawn.Runner.PID != os.Getpid() || beforeSpawn.Child != nil || beforeSpawn.Observation != nil || beforeSpawn.MessageDelivery != nil || beforeSpawn.OutputSeq != 17 {
		t.Fatalf("unexpected prepared health %+v", beforeSpawn)
	}
	child := healthFixtureChild(t, &run)
	for _, tc := range []struct{ observation, delivery, state string }{
		{healthEmptyObservation, "null", ""},
		{healthGapObservation, `{"state":"accounting_pending","message_id":37}`, "accounting_pending"},
		{"null", `{"state":"fenced","message_id":37}`, "fenced"},
	} {
		got, err := DecodeHealth(healthReply(run, tc.observation, tc.delivery), run)
		if err != nil {
			t.Fatalf("observation %s, delivery %s: %v", tc.observation, tc.delivery, err)
		}
		if got.Child == nil || got.Child.PID != child.Process.Pid || (got.Observation == nil) != (tc.observation == "null") {
			t.Fatalf("unexpected started health %+v", got)
		}
		if tc.state == "" {
			if got.MessageDelivery != nil || got.Observation.Eligibility != "composer_empty" {
				t.Fatalf("unexpected ready observation %+v", got)
			}
		} else if got.MessageDelivery == nil || got.MessageDelivery.State != tc.state || got.MessageDelivery.MessageID != 37 {
			t.Fatalf("unexpected decoded delivery %+v", got.MessageDelivery)
		}
		if tc.observation == healthGapObservation {
			o := got.Observation
			if !o.Degraded || o.GapOpenSince == nil || *o.GapOpenSince != "2027-01-01T00:00:00.000000+00:00" || o.WriterDiagnostic == nil || *o.WriterDiagnostic != "database is locked" || o.Geometry == nil || !o.Geometry.BelowMinimum {
				t.Fatalf("unexpected gap observation %+v", o)
			}
		}
	}
}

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

func TestDecodeHealthRejectsInvalidObservationsAndDelivery(t *testing.T) {
	run := healthFixtureRun(t)
	assertHealthError(t, healthReply(run, healthEmptyObservation, "null"), run, "health observation requires a started child")
	assertHealthError(t, healthReply(run, "null", `{"state":"fenced","message_id":37}`), run, "health delivery requires a started child")
	healthFixtureChild(t, &run)
	for _, tc := range []struct{ name, observation, from, to string }{
		{"visible form cannot permit input", healthEmptyObservation, `"not_visible"`, `"visible"`},
		{"pending work cannot permit input", healthEmptyObservation, `"pending_count":0`, `"pending_count":1`},
		{"degradation cannot permit input", healthEmptyObservation, `"degraded":false,"diagnostic":null`, `"degraded":true,"diagnostic":"sink_unavailable"`},
		{"pending capacity", healthGapObservation, `"pending_count":1`, `"pending_count":131`},
		{"degraded diagnostic required", healthGapObservation, `"diagnostic":"sink_unavailable"`, `"diagnostic":null`},
		{"unrecognized diagnostic", healthGapObservation, `"sink_unavailable"`, `"private diagnostic"`},
		{"writer diagnostic bound", healthGapObservation, `"database is locked"`, `"` + strings.Repeat("x", 513) + `"`},
		{"writer diagnostic control bytes", healthGapObservation, `"database is locked"`, `"private\nvalue"`},
		{"eligibility enum", healthGapObservation, `"hold:gap"`, `"hold:undefined"`},
		{"gap time belongs to gap hold", healthGapObservation, `"hold:gap"`, `"hold:unknown"`},
		{"gap time is RFC3339", healthGapObservation, `"2027-01-01T00:00:00.000000+00:00"`, `"yesterday"`},
		{"geometry agrees with minimum", healthGapObservation, `"below_minimum":true`, `"below_minimum":false`},
		{"nullable diagnostic required", healthEmptyObservation, `"writer_diagnostic":null,`, ""},
		{"extra observation field", healthGapObservation, `"visibility":`, `"screen":"private screen","visibility":`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			body := healthReply(run, tc.observation, "null")
			assertHealthError(t, replaceHealth(t, body, tc.from, tc.to), run, "invalid runner health response")
		})
	}
	assertHealthError(t, healthReply(run, "null", `{"state":"private wire value","message_id":1}`), run, "invalid runner health response")
	assertHealthError(t, healthReply(run, "null", `{"state":"fenced","message_id":0}`), run, "health delivery message ID must be positive")
}

func TestDecodeHealthRequiresSelectedIdentityAndCurrentGenerations(t *testing.T) {
	run := healthFixtureRun(t)
	child := healthFixtureChild(t, &run)
	good := healthReply(run, "null", "null")
	const identityMismatch = "control run/database/nonce/epoch identity mismatch"
	for _, tc := range []struct{ from, to string }{
		{`"fleet_id":4`, `"fleet_id":8`},
		{`"member_id":9`, `"member_id":8`},
		{`"director_member_id":14`, `"director_member_id":8`},
		{`"run_id":7`, `"run_id":8`},
		{`"owner_epoch":2`, `"owner_epoch":8`},
		{run.LaunchNonce, strings.Repeat("b", 64)},
		{`"inode":2`, `"inode":8`},
	} {
		assertHealthError(t, replaceHealth(t, good, tc.from, tc.to), run, identityMismatch)
	}
	staleOwner := run
	staleOwner.OwnerStartIdentity += ":stale"
	assertHealthError(t, good, staleOwner, "health runner generation mismatch")
	staleRunner := staleOwner
	staleRunner.RunnerStartIdentity = &staleOwner.OwnerStartIdentity
	assertHealthError(t, healthReply(staleRunner, "null", "null"), staleRunner, "health runner generation mismatch")
	assertHealthError(t, replaceHealth(t, good, `"child":`+healthProcess(*run.ChildPID, *run.ChildStartIdentity), `"child":null`), run, "health omitted native child identity")
	staleChild := run
	childGeneration := *run.ChildStartIdentity + ":stale"
	staleChild.ChildStartIdentity = &childGeneration
	assertHealthError(t, healthReply(staleChild, "null", "null"), staleChild, "health child generation mismatch")
	if err := child.Process.Kill(); err != nil {
		t.Fatal(err)
	}
	var killed *exec.ExitError
	if err := child.Wait(); !errors.As(err, &killed) {
		t.Fatalf("reap killed child: %v", err)
	}
	assertHealthError(t, good, run, "health child generation mismatch")
}

func healthFixtureRun(t *testing.T) broker.RunRecord {
	t.Helper()
	identity, err := storage.DecodeIdentity(healthFixtureDB)
	if err != nil {
		t.Fatal(err)
	}
	runner, err := host.InspectProcess(os.Getpid())
	if err != nil || runner == nil {
		t.Fatalf("inspect test runner: %+v, %v", runner, err)
	}
	pid, generation := int64(runner.Identity.PID), runner.Identity.StartIdentity
	return broker.RunRecord{
		RunID: 7, FleetID: 4, MemberID: 9, DirectorMemberID: 14, LaunchNonce: strings.Repeat("a", 64),
		DatabaseIdentity: identity, DatabaseIdentityJSON: healthFixtureDB, OwnerEpoch: 2, Status: "prepared",
		OwnerKind: "runner", OwnerPID: pid, OwnerStartIdentity: generation, RunnerPID: &pid, RunnerStartIdentity: &generation,
	}
}

func healthFixtureChild(t *testing.T, run *broker.RunRecord) *exec.Cmd {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	child := exec.CommandContext(ctx, "/bin/sleep", "30")
	if err := child.Start(); err != nil {
		cancel()
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cancel()
		if child.ProcessState == nil {
			_ = child.Wait()
		}
	})
	observed, err := host.InspectProcess(child.Process.Pid)
	if err != nil || observed == nil || observed.Zombie {
		t.Fatalf("inspect child: %+v, %v", observed, err)
	}
	pid, generation := int64(observed.Identity.PID), observed.Identity.StartIdentity
	started := "2027-01-01T00:00:00.000000+00:00"
	run.ChildPID, run.ChildStartIdentity, run.StartedAt, run.Status = &pid, &generation, &started, "running"
	return child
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
