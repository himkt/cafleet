package cli

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/lifecycle"
)

const permissionCLIToken = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
const permissionCLIHelpHint = "\n\nFor more information, try '--help'.\n"
const permissionCLIRespondUsage = "\n\nUsage: cafleet permission respond --event-id <EVENT_ID> --from-member-id <DIRECTOR_MEMBER_ID> --expected-run-id <EXPECTED_RUN_ID> --expected-owner-epoch <EXPECTED_OWNER_EPOCH> --request-token <REQUEST_TOKEN> <--decision <DECISION>|--choice <CHOICE>> <INTERACTION_ID>"

func permissionCLIRespondArgs(director, epoch, token string, answer ...string) []string {
	return append([]string{"permission", "respond", "41", "--event-id", "51", "--from-member-id", director,
		"--expected-run-id", "31", "--expected-owner-epoch", epoch, "--request-token", token}, answer...)
}

func TestPermissionCLIRejectsInvalidAnswersAndMissingPins(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		requiredUsage := permissionCLIRespondUsage + permissionCLIHelpHint
		pinsWithoutEpoch := []string{"permission", "respond", "41", "--event-id", "51", "--from-member-id", "1",
			"--expected-run-id", "31", "--request-token", permissionCLIToken, "--decision", "deny"}
		for _, tc := range []struct {
			name string
			args []string
			want string
		}{
			{"inspect requires positive interaction", []string{"permission", "inspect", "0", "--event-id", "51", "--from-member-id", "1"},
				"error: invalid value '0' for '<INTERACTION_ID>': a positive assigned ID is required" + permissionCLIHelpHint},
			{"inspect requires Director", []string{"permission", "inspect", "41", "--event-id", "51"},
				"error: the following required arguments were not provided: --from-member-id <DIRECTOR_MEMBER_ID>\n\nUsage: cafleet permission inspect --event-id <EVENT_ID> --from-member-id <DIRECTOR_MEMBER_ID> <INTERACTION_ID>" + permissionCLIHelpHint},
			{"respond requires owner epoch", pinsWithoutEpoch,
				"error: the following required arguments were not provided: --expected-owner-epoch <EXPECTED_OWNER_EPOCH>" + requiredUsage},
			{"respond requires exactly one answer", permissionCLIRespondArgs("1", "3", permissionCLIToken),
				"error: the following required arguments were not provided: <--decision <DECISION>|--choice <CHOICE>>" + requiredUsage},
			{"decision conflicts with choice", permissionCLIRespondArgs("1", "3", permissionCLIToken, "--decision", "deny", "--choice", "later"),
				"error: the argument '--decision <DECISION>' cannot be used with '--choice <CHOICE>'" + requiredUsage},
			{"only known semantic decisions", permissionCLIRespondArgs("1", "3", permissionCLIToken, "--decision", "approved"),
				"error: invalid value 'approved' for '--decision <DECISION>' (possible values: allow, deny)" + permissionCLIHelpHint},
			{"choice ID has wire shape", permissionCLIRespondArgs("1", "3", permissionCLIToken, "--choice", "Not Now"),
				"error: invalid value 'Not Now' for '--choice <CHOICE>': a choice id is 1-64 bytes of lowercase hyphen-separated words" + permissionCLIHelpHint},
			{"token shape", permissionCLIRespondArgs("1", "3", "abc", "--decision", "deny"),
				"error: invalid value 'abc' for '--request-token <REQUEST_TOKEN>': a lowercase 64-hex request token is required" + permissionCLIHelpHint},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, processObservation{Status: 2, Stderr: tc.want},
					append([]string{"--database-url", fixture.url("missing")}, tc.args...)...)
			})
		}
	})
}

func TestPermissionCLIRefusesBeforeOpeningNativeControl(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		f := seedEventCLI(t, fixture)
		scratch := setupFixture{sandbox: fixture.paritySandbox}
		before := setupTree(t, scratch, false)
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: no cafleet database; run 'cafleet setup'\ninteraction_id=41\n"},
			"--database-url", fixture.url("missing"), "permission", "inspect", "41", "--event-id", "51", "--from-member-id", "1", "--json")
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: Interaction 99 not found\ninteraction_id=99\n"},
			"permission", "--database-url", f.url, "inspect", "99", "--event-id", "51", "--from-member-id", "1")
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: permission inspection identity mismatch\nrun_id=31 interaction_id=41\n"},
			"--database-url", f.url, "permission", "inspect", "41", "--event-id", "51", "--from-member-id", "2", "--json")
		fixture.check(t, processObservation{Status: 1,
			Stderr: "Error: 'cafleet permission respond' is a Director-only command and member 2 is not the root Director of fleet 1; send the request to your Director.\n"},
			append([]string{"--database-url", f.url}, permissionCLIRespondArgs("2", "3", permissionCLIToken, "--decision", "deny", "--json")...)...)
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: permission owner epoch changed\nrun_id=31 interaction_id=41\n"},
			append([]string{"--database-url", f.url}, permissionCLIRespondArgs("1", "4", permissionCLIToken, "--choice", "later", "--json")...)...)
		assertSetupTree(t, setupTree(t, scratch, false), before)
	})
}

func TestPermissionCLIRendersTypedInspection(t *testing.T) {
	const identity = `{"backend":"opencode","native_version":"2.4.5","rule_id":"opencode-shell-allow-enter","screen_seq":5}`
	evidence := fmt.Sprintf(`%s,"evidence_digest":"%x"}`, identity[:len(identity)-1], sha256.Sum256([]byte(identity)))
	base := control.InputInspection{
		EventID: 11, MessageID: 14, MemberID: 3, FleetID: 2, DirectorMemberID: 1,
		RunID: 7, OwnerEpoch: 2, InteractionID: 12, EpisodeSeq: 1,
		Classification: new("permission_request"), Visibility: "visible", Backend: "opencode",
		NativeVersion: new("2.4.5"), AnswerRuleID: new("opencode-shell-allow-enter"), AnswerCapability: "tested",
		SupportedDecisions: []string{"allow", "deny"}, SupportedChoices: []control.InputSupportedChoice{},
		RequestToken: new(permissionCLIToken), OutputSeq: 5, Evidence: json.RawMessage(evidence),
	}
	const heading = "Permission: interaction=12 event=11 member=3 run=7 epoch=2 visibility="
	const fields = `{"request":{"event_id":11,"message_id":14,"member_id":3,"fleet_id":2,"director_member_id":1,` +
		`"run_id":7,"owner_epoch":2,"interaction_id":12,"episode_seq":1,`
	wantText := heading + "visible answers=allow,deny\nRequest: token=" + permissionCLIToken +
		" output_seq=5 rule=opencode-shell-allow-enter\nMissing evidence: arguments,cwd\n"
	wantJSON := fields + `"classification":"permission_request","visibility":"visible","backend":"opencode","native_version":"2.4.5",` +
		`"answer_rule_id":"opencode-shell-allow-enter","answer_capability":"tested","capability_reason":null,` +
		`"supported_decisions":["allow","deny"],"supported_choices":[],"request_token":"` + permissionCLIToken +
		`","output_seq":5,"evidence":` + evidence + `,"missing_evidence":["arguments","cwd"]}}` + "\n"
	assertCLIPermissionInspection(t, base, []lifecycle.MissingEvidence{"arguments", "cwd"}, wantText, wantJSON)

	question := base
	question.Classification, question.AnswerRuleID = new("question"), nil
	question.SupportedDecisions = []string{}
	question.SupportedChoices = []control.InputSupportedChoice{
		{ChoiceID: "not-now", Label: "Not now", Scope: "persistent"},
		{ChoiceID: "dont-show-again", Label: "Don't show again", Scope: "persistent"},
	}
	wantText = heading + "visible answers=not-now,dont-show-again\nRequest: token=" + permissionCLIToken + " output_seq=5 rule=-\n"
	wantJSON = fields + `"classification":"question","visibility":"visible","backend":"opencode","native_version":"2.4.5",` +
		`"answer_rule_id":null,"answer_capability":"tested","capability_reason":null,"supported_decisions":[],"supported_choices":` +
		`[{"choice_id":"not-now","label":"Not now","scope":"persistent"},{"choice_id":"dont-show-again","label":"Don't show again","scope":"persistent"}],` +
		`"request_token":"` + permissionCLIToken + `","output_seq":5,"evidence":` + evidence + `,"missing_evidence":[]}}` + "\n"
	assertCLIPermissionInspection(t, question, nil, wantText, wantJSON)

	unavailable := base
	unavailable.Classification, unavailable.RequestToken, unavailable.AnswerRuleID = nil, nil, nil
	unavailable.Visibility, unavailable.AnswerCapability = "not_visible", "unknown"
	unavailable.CapabilityReason = new("native profile unavailable")
	unavailable.SupportedDecisions = []string{}
	wantText = heading + "not_visible answers=-\nRequest: token=- output_seq=5 rule=-\nCapability: native profile unavailable\n"
	wantJSON = fields + `"classification":null,"visibility":"not_visible","backend":"opencode","native_version":"2.4.5",` +
		`"answer_rule_id":null,"answer_capability":"unknown","capability_reason":"native profile unavailable",` +
		`"supported_decisions":[],"supported_choices":[],"request_token":null,"output_seq":5,"evidence":` + evidence +
		`,"missing_evidence":[]}}` + "\n"
	assertCLIPermissionInspection(t, unavailable, nil, wantText, wantJSON)
}

func assertCLIPermissionInspection(t *testing.T, value control.InputInspection, missing []lifecycle.MissingEvidence, text, json string) {
	t.Helper()
	for _, tc := range []struct {
		json bool
		want string
	}{{false, text}, {true, json}} {
		var stdout bytes.Buffer
		if err := emitPermissionInspection(&stdout, value, missing, tc.json); err != nil || stdout.String() != tc.want {
			t.Errorf("inspection json=%v: stdout %q, error %v; want %q", tc.json, stdout.String(), err, tc.want)
		}
	}
}

func TestPermissionCLIEmitsTypedResponseBeforeRefusal(t *testing.T) {
	base := control.InputPermissionResponse{
		MemberID: 3, RunID: 7, OwnerEpoch: 2, InteractionID: 12, EventID: 11,
		Status: "accepted", Stage: "submitted", Decision: new("deny"),
	}
	rejected := base
	rejected.Status, rejected.Stage, rejected.Reason = "rejected", "zero_bytes", new("stale token")
	rejected.Decision, rejected.Choice = nil, new("not-now")
	for _, tc := range []struct {
		name             string
		reply            control.InputPermissionResponse
		text, json, want string
	}{
		{"accepted decision", base,
			"Permission response: interaction=12 run=7 decision=deny choice=- status=accepted stage=submitted output_seq=-\n",
			`{"response":{"status":"accepted","member_id":3,"run_id":7,"owner_epoch":2,"interaction_id":12,"event_id":11,"decision":"deny","choice":null,"stage":"submitted","output_seq":null,"reason":null}}` + "\n", ""},
		{"rejected choice", rejected,
			"Permission response: interaction=12 run=7 decision=- choice=not-now status=rejected stage=zero_bytes output_seq=-\nReason: stale token\n",
			`{"response":{"status":"rejected","member_id":3,"run_id":7,"owner_epoch":2,"interaction_id":12,"event_id":11,"decision":null,"choice":"not-now","stage":"zero_bytes","output_seq":null,"reason":"stale token"}}` + "\n",
			"permission response rejected for interaction 12: stale token"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			for _, format := range []struct {
				json bool
				want string
			}{{false, tc.text}, {true, tc.json}} {
				var stdout bytes.Buffer
				err := emitPermissionResponse(&stdout, tc.reply, format.json)
				if stdout.String() != format.want {
					t.Errorf("response json=%v: stdout %q; want %q", format.json, stdout.String(), format.want)
				}
				if tc.want == "" && err != nil || tc.want != "" && (err == nil || err.Error() != tc.want) {
					t.Errorf("response error = %v; want %q", err, tc.want)
				}
				if err != nil && strings.Contains(err.Error(), permissionCLIToken) {
					t.Fatal("permission response error exposed the request token")
				}
			}
		})
	}
}
