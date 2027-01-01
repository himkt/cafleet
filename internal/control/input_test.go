package control

import (
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/clock"
)

const inputWirePrompt = `"kind":"submit_prompt","operation_key":"fixture:prompt","literal":"private literal 世界"`
const inputWireQuery = `"kind":"receipt","action":"query","operation_key":"fixture:query"`
const inputWireReconcile = `"kind":"receipt","action":"reconcile","input_id":13,"expected_state":"uncertain","disposition":"submitted","evidence_ref":"private evidence"`
const inputWireInspect = `"kind":"permission_inspect","interaction_id":12,"event_id":11`
const inputWireQueued = `"kind":"submission","submission":{"status":"queued","input_id":13,"stage":"zero_bytes","output_seq":null,"reason":"waiting","delivery":{"status":"queued","method":null,"reason":"interaction_open"}}`

func inputWireRespond(answer string) string {
	return `"kind":"permission_respond","interaction_id":12,"event_id":11,"request_token":"` +
		strings.Repeat("a", 64) + `",` + answer
}

func inputWireRequest(operation string) string {
	return `{"protocol_version":3,"identity":{"database_identity_json":{"canonical_path":"/private/db","instance_id":"` +
		strings.Repeat("b", 32) + `","device":1,"inode":2},"fleet_id":2,"member_id":3,"director_member_id":1,"run_id":7,` +
		`"owner_epoch":2,"launch_nonce":"` + strings.Repeat("c", 64) + `"},"expires_at_mono_ns":50000000000,` + operation + `}`
}

func inputWireReply(result string) string {
	return `{"protocol_version":3,"result":{` + result + `}}`
}

func inputWireFrame(body string) []byte {
	return append(binary.BigEndian.AppendUint32(nil, uint32(len(body))), body...)
}

func mustInputWireRequest(t *testing.T, operation string) InputRequest {
	t.Helper()
	request, err := DecodeInputRequest([]byte(inputWireRequest(operation)))
	if err != nil {
		t.Fatal(err)
	}
	return request
}

func expectPrivateInputWireError(t *testing.T, err error) {
	t.Helper()
	if err == nil {
		t.Fatal("accepted an invalid input control object")
	}
	for _, secret := range []string{"private literal", "private evidence", "/private/db", "private-id", strings.Repeat("a", 64)} {
		if strings.Contains(err.Error(), secret) {
			t.Fatal("control error exposed private request or reply content")
		}
	}
}

func assertInputWireFrame(t *testing.T, got []byte, err error, body string) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != string(inputWireFrame(body)) {
		t.Errorf("unexpected input control frame (got %d bytes, want %d)", len(got), len(body)+4)
	}
}

func TestInputRequestWireRoundTripsExactVariants(t *testing.T) {
	for _, tc := range []struct{ name, kind, action, operation string }{
		{"prompt", "submit_prompt", "", inputWirePrompt},
		{"exec", "submit_exec", "", `"kind":"submit_exec","operation_key":"fixture:exec","literal":"pwd"`},
		{"inspect", "permission_inspect", "", inputWireInspect},
		{"respond decision", "permission_respond", "", inputWireRespond(`"decision":"allow"`)},
		{"respond choice", "permission_respond", "", inputWireRespond(`"choice":"not-now"`)},
		{"query", "receipt", "query", inputWireQuery},
		{"retire", "receipt", "retire", `"kind":"receipt","action":"retire","input_id":13`},
		{"reconcile", "receipt", "reconcile", inputWireReconcile},
	} {
		t.Run(tc.name, func(t *testing.T) {
			request := mustInputWireRequest(t, tc.operation)
			if request.Kind != tc.kind || request.Action != tc.action || request.ExpiresAtMonoNS != 50_000_000_000 ||
				request.Identity.RunID != 7 || request.Identity.OwnerEpoch != 2 || request.Identity.MemberID != 3 {
				t.Fatal("decoded request lost its operation, expiration, or identity")
			}
			got, err := EncodeInputRequest(request)
			assertInputWireFrame(t, got, err, inputWireRequest(tc.operation))
		})
	}

	request := mustInputWireRequest(t, inputWirePrompt)
	body := inputWireRequest(inputWirePrompt)
	literal := "界" + strings.Repeat("x", 65_536-len(body)+len(request.Literal)-len("界"))
	request.Literal = literal
	want := strings.Replace(body, "private literal 世界", literal, 1)
	got, err := EncodeInputRequest(request)
	assertInputWireFrame(t, got, err, want)
	request.Literal += "x"
	if _, err := EncodeInputRequest(request); err == nil {
		t.Fatal("encoded an input body above the 65,536-byte limit")
	}
}

func TestInputRequestWireRejectsInvalidAndDuplicateFields(t *testing.T) {
	prompt := inputWireRequest(inputWirePrompt)
	reconcile := inputWireRequest(inputWireReconcile)
	answer := inputWireRequest(inputWireRespond(`"decision":"allow"`))
	for _, tc := range []struct{ name, body string }{
		{"old version", strings.Replace(prompt, `"protocol_version":3`, `"protocol_version":2`, 1)},
		{"float version", strings.Replace(prompt, `"protocol_version":3`, `"protocol_version":3.0`, 1)},
		{"float expiration", strings.Replace(prompt, ":50000000000", ":50000000000.0", 1)},
		{"zero expiration", strings.Replace(prompt, ":50000000000", ":0", 1)},
		{"missing literal", strings.Replace(prompt, `,"literal":"private literal 世界"`, "", 1)},
		{"multiline literal", strings.Replace(prompt, "private literal 世界", `private literal\nnext`, 1)},
		{"blank operation key", strings.Replace(prompt, "fixture:prompt", " ", 1)},
		{"duplicate member ID", strings.Replace(prompt, `"member_id":3`, `"member_id":3,"member_id":3`, 1)},
		{"unknown prompt field", strings.Replace(prompt, `"kind":"submit_prompt"`, `"kind":"submit_prompt","input_kind":"prompt"`, 1)},
		{"relative database path", strings.Replace(prompt, "/private/db", "private-id/relative", 1)},
		{"invalid launch nonce", strings.Replace(prompt, strings.Repeat("c", 64), "private-id", 1)},
		{"two answer keys", strings.Replace(answer, `"decision":"allow"`, `"decision":"allow","choice":"not-now"`, 1)},
		{"unused request answer explicitly null", strings.Replace(answer, `"decision":"allow"`, `"decision":"allow","choice":null`, 1)},
		{"invalid choice", inputWireRequest(inputWireRespond(`"choice":"Not Now"`))},
		{"invalid token", strings.Replace(answer, strings.Repeat("a", 64), "private-id", 1)},
		{"receipt field from other action", inputWireRequest(inputWireQuery + `,"input_id":13`)},
		{"reconcile evidence contains a control", strings.Replace(reconcile, "private evidence", `private evidence\n`, 1)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := DecodeInputRequest([]byte(tc.body))
			expectPrivateInputWireError(t, err)
		})
	}
	request := mustInputWireRequest(t, inputWirePrompt)
	request.ExpiresAtMonoNS = 0
	_, err := EncodeInputRequest(request)
	expectPrivateInputWireError(t, err)
}

func mustInputWireReply(t *testing.T, request InputRequest, body string) InputReply {
	t.Helper()
	reply, err := DecodeInputReply([]byte(body), request)
	if err != nil {
		t.Fatal(err)
	}
	got, err := EncodeInputReply(reply, nil)
	assertInputWireFrame(t, got, err, body)
	return reply
}

func TestInputSubmissionReplyWireRejectsInvalidProjections(t *testing.T) {
	request := mustInputWireRequest(t, inputWirePrompt)
	body := inputWireReply(inputWireQueued)
	reply := mustInputWireReply(t, request, body)
	if reply.Submission == nil || reply.Submission.InputID == nil || *reply.Submission.InputID != 13 {
		t.Fatal("queued submission lost its durable receipt ID")
	}
	for _, tc := range []struct{ name, old, replacement string }{
		{"float version", `"protocol_version":3`, `"protocol_version":3.0`},
		{"missing required null", `,"output_seq":null`, ""},
		{"duplicate nested ID", `"input_id":13`, `"input_id":13,"input_id":13`},
		{"no durable input ID", `"input_id":13`, `"input_id":null`},
		{"nonzero stage", `"stage":"zero_bytes"`, `"stage":"partial"`},
		{"mismatched delivery status", `"delivery":{"status":"queued"`, `"delivery":{"status":"held"`},
		{"simultaneous result and error", `"result":{`, `"error":"failed","result":{`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := DecodeInputReply([]byte(strings.Replace(body, tc.old, tc.replacement, 1)), request)
			expectPrivateInputWireError(t, err)
		})
	}

	errorBody := `{"protocol_version":3,"error":"fixture refusal"}`
	if _, err := DecodeInputReply([]byte(errorBody), request); err == nil || err.Error() != "runner control: fixture refusal" {
		t.Fatalf("runner refusal: %v", err)
	}
	frame, err := EncodeInputReply(InputReply{}, fmt.Errorf("fixture refusal"))
	assertInputWireFrame(t, frame, err, errorBody)
}

func TestInputReceiptReplyWireBindsActionAndID(t *testing.T) {
	const missing = `"kind":"receipt","receipt":{"status":"missing","input_id":null}`
	const present = `"kind":"receipt","receipt":{"status":"present","input_id":13}`
	const retired = `"kind":"receipt","receipt":{"status":"retired","input_id":13}`
	const settled = `"kind":"receipt","receipt":{"status":"settled","input_id":13}`
	query := mustInputWireRequest(t, inputWireQuery)
	retire := mustInputWireRequest(t, `"kind":"receipt","action":"retire","input_id":13`)
	reconcile := mustInputWireRequest(t, inputWireReconcile)
	mustInputWireReply(t, query, inputWireReply(missing))
	mustInputWireReply(t, query, inputWireReply(present))
	mustInputWireReply(t, retire, inputWireReply(retired))
	mustInputWireReply(t, reconcile, inputWireReply(settled))
	for _, tc := range []struct {
		name, wire string
		request    InputRequest
	}{
		{"missing receipt requires explicit null", strings.Replace(missing, `,"input_id":null`, "", 1), query},
		{"present ID is positive", strings.Replace(present, ":13", ":0", 1), query},
		{"legacy extended receipt", strings.Replace(present, `"input_id":13`, `"input_id":13,"submission":null`, 1), query},
		{"retire request cannot return settled", settled, retire},
		{"reconcile reply ID is bound", strings.Replace(settled, ":13", ":14", 1), reconcile},
		{"reply kind differs", present, mustInputWireRequest(t, inputWirePrompt)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := DecodeInputReply([]byte(inputWireReply(tc.wire)), tc.request)
			expectPrivateInputWireError(t, err)
		})
	}
}

func TestInputPermissionReplyWireBindsOwnerAndSelectedAnswer(t *testing.T) {
	request := mustInputWireRequest(t, inputWireRespond(`"decision":"allow"`))
	response := inputWireReply(`"kind":"permission_response","response":{"status":"uncertain","member_id":3,"run_id":7,` +
		`"owner_epoch":2,"interaction_id":12,"event_id":11,"decision":"allow","choice":null,"stage":"partial","output_seq":2,"reason":"short write"}`)
	mustInputWireReply(t, request, response)
	for _, tc := range []struct{ name, old, replacement string }{
		{"wrong decision", `"decision":"allow"`, `"decision":"deny"`},
		{"missing unused key", `,"choice":null`, ""},
		{"wrong event", `"event_id":11`, `"event_id":12`},
		{"invalid status stage pair", `"status":"uncertain"`, `"status":"accepted"`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := DecodeInputReply([]byte(strings.Replace(response, tc.old, tc.replacement, 1)), request)
			expectPrivateInputWireError(t, err)
		})
	}

	inspect := mustInputWireRequest(t, inputWireInspect)
	const metadata = `{"backend":"claude","native_version":"2.1.312","rule_id":"claude-auto-startup","screen_seq":5}`
	evidence := fmt.Sprintf(`%s,"evidence_digest":"%x"}`, metadata[:len(metadata)-1], sha256.Sum256([]byte(metadata)))
	inspection := inputWireReply(`"kind":"inspection","request":{"event_id":11,"message_id":14,"member_id":3,"fleet_id":2,` +
		`"director_member_id":1,"run_id":7,"owner_epoch":2,"interaction_id":12,"episode_seq":1,"classification":"question",` +
		`"visibility":"visible","backend":"claude","native_version":"2.1.312","answer_rule_id":null,"answer_capability":"tested",` +
		`"capability_reason":null,"supported_decisions":[],"supported_choices":[{"choice_id":"not-now","label":"Not now","scope":"persistent"},` +
		`{"choice_id":"later","label":"Later","scope":"persistent"}],"request_token":"` + strings.Repeat("a", 64) +
		`","output_seq":5,"evidence":` + evidence + `}`)
	mustInputWireReply(t, inspect, inspection)
	for _, tc := range []struct{ name, old, replacement string }{
		{"stale owner epoch", `"owner_epoch":2`, `"owner_epoch":3`},
		{"question mixes choices and decisions", `"supported_decisions":[]`, `"supported_decisions":["allow"]`},
		{"duplicate semantic choice", `"choice_id":"later"`, `"choice_id":"not-now"`},
		{"mismatched evidence sequence", `"output_seq":5`, `"output_seq":6`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := DecodeInputReply([]byte(strings.Replace(inspection, tc.old, tc.replacement, 1)), inspect)
			expectPrivateInputWireError(t, err)
		})
	}
}

func TestInputDispatchUsesFirstHeaderTimeAndRejectsExpiryBeforeEffects(t *testing.T) {
	const cutoff = 5 * time.Second
	start := time.Now()
	for _, tc := range []struct {
		name       string
		tailDelay  time.Duration
		hostNS     uint64
		wantOffset time.Duration
	}{
		{"fresh request is capped from the first header byte", 4 * time.Second, 10_000_000_000, cutoff},
		{"earlier host expiration limits the live dispatch", time.Second, 49_000_000_000, 2 * time.Second},
		{"slow body reaches the admission cap", cutoff, 10_000_000_000, 0},
		{"host expiration is reached first", time.Second, 50_000_000_000, 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			wire := inputWireFrame(inputWireRequest(inputWirePrompt))
			var decoder Decoder
			if frames, err := decoder.Feed(wire[:1], start); err != nil || len(frames) != 0 {
				t.Fatalf("admit partial header: %d frames, %v", len(frames), err)
			}
			received := start.Add(tc.tailDelay)
			frames, err := decoder.Feed(wire[1:], received)
			if err != nil || len(frames) != 1 {
				t.Fatalf("admit complete request: %d frames, %v", len(frames), err)
			}
			sample := clock.Sample{Before: received, After: received, MonotonicNS: tc.hostNS}
			var effects []string
			_, err = DispatchInput(frames[0], sample, func(request InputRequest, deadline time.Time) (InputReply, error) {
				effects = append(effects, request.Literal)
				if !deadline.Equal(start.Add(tc.wantOffset)) {
					t.Errorf("dispatch deadline offset = %v, want %v", deadline.Sub(start), tc.wantOffset)
				}
				return InputReply{}, nil
			})
			if tc.wantOffset == 0 {
				if err == nil || err.Error() != "operation exceeded its deadline" || len(effects) != 0 {
					t.Fatalf("expired dispatch: err=%v, effects=%d", err, len(effects))
				}
			} else if err != nil || len(effects) != 1 || effects[0] != "private literal 世界" {
				t.Fatalf("live dispatch: err=%v, effects=%d", err, len(effects))
			}
		})
	}
}
