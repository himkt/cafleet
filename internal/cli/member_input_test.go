package cli

import (
	"bytes"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestMemberInputCLIDispatchesOriginalLiteralAndPrintsDurableReceipt(t *testing.T) {
	fixture := newMemberInputTestFixture(t)
	file := filepath.Join(filepath.Dir(fixture.path), "command file")
	if err := os.WriteFile(file, []byte("echo 雪\r\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, verb, literal, stdin string
		body                       []string
		stdout                     string
	}{
		{"prompt text", "prompt", "ask λ", "", []string{"ask λ"},
			"Sent prompt to member worker (%2).\nDelivery: status=submitted method=profile reason=-\nInput: 1\n"},
		{"prompt JSON", "prompt", "ask 雪 <pane>", "", []string{"--json", "ask 雪 <pane>"},
			`{"member_id":2,"pane_id":"%2","text":"ask 雪 <pane>","input_id":2,"delivery":{"status":"submitted","method":"profile","reason":null}}` + "\n"},
		{"exec inline text", "exec", "echo λ", "", []string{"echo λ"},
			"Dispatched native command to member 2 (%2). Inspect the pane for its result.\nDelivery: status=submitted method=profile reason=-\nInput: 3\n"},
		{"exec file JSON", "exec", "echo 雪", "", []string{"--file", file, "--json"},
			`{"member_id":2,"pane_id":"%2","coding_agent":"claude","command":"echo 雪","dispatched":true,"input_id":4,"delivery":{"status":"submitted","method":"profile","reason":null}}` + "\n"},
		{"exec stdin preserves spaces", "exec", "  pwd  ", "  pwd  \n", []string{"--file", "-", "--json"},
			`{"member_id":2,"pane_id":"%2","coding_agent":"claude","command":"  pwd  ","dispatched":true,"input_id":5,"delivery":{"status":"submitted","method":"profile","reason":null}}` + "\n"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			calls := 0
			submit := fixture.submit(t, tc.verb, tc.literal, fixture.url, "accepted", &calls)
			args := append([]string{"member", tc.verb, "2", "--from-member-id=1"}, tc.body...)
			got := fixture.invoke(strings.NewReader(tc.stdin), submit, args...)
			if got != (processObservation{Stdout: tc.stdout}) || calls != 1 {
				t.Fatalf("command = %+v; callback called %d times, want one call and stdout %q", got, calls, tc.stdout)
			}
		})
	}
	if got := brokerScalar(t, fixture.conn, "SELECT count(*) FROM member_input_operations WHERE state='accepted'"); got != "5" {
		t.Fatalf("accepted durable receipts = %s, want 5", got)
	}
}

func TestMemberInputCLIQueuedReceiptUsesOriginalExplicitSelector(t *testing.T) {
	fixture := newMemberInputTestFixture(t)
	alias := filepath.Join(filepath.Dir(fixture.path), "O'Brien team.db")
	if err := os.Symlink(fixture.path, alias); err != nil {
		t.Fatal(err)
	}
	selector := "sqlite:///" + alias
	fixture.url = selector
	wantSuffix := " --database-url '" + strings.ReplaceAll(selector, "'", `'\''`) + "' for its result.\n"
	for i, tc := range []struct{ verb, noun string }{{"prompt", "prompt"}, {"exec", "native command"}} {
		calls := 0
		submit := fixture.submit(t, tc.verb, "native literal", selector, "queued", &calls)
		got := fixture.invoke(strings.NewReader(""), submit, "member", tc.verb, "2", "--from-member-id", "1", "native literal")
		inputID := i + 1
		want := fmt.Sprintf("Queued %s for member 2 (%%2).\nDelivery: status=queued method=- reason=interaction_open\nInput: %d\nThe member's runner will retry it after the blocking work ends; run cafleet input show %d --json", tc.noun, inputID, inputID) + wantSuffix
		if got != (processObservation{Stdout: want}) || calls != 1 {
			t.Fatalf("queued %s = %+v, calls %d, want %q", tc.verb, got, calls, want)
		}
	}
	calls := 0
	submit := fixture.submit(t, "exec", "native literal", selector, "queued", &calls)
	got := fixture.invoke(strings.NewReader(""), submit, "member", "exec", "2", "--from-member-id", "1", "native literal", "--json")
	want := `{"member_id":2,"pane_id":"%2","coding_agent":"claude","command":"native literal","dispatched":false,"input_id":3,"delivery":{"status":"queued","method":null,"reason":"interaction_open"}}` + "\n"
	if got != (processObservation{Stdout: want}) || calls != 1 {
		t.Fatalf("queued exec JSON = %+v, calls %d, want %q", got, calls, want)
	}
}

func TestMemberInputCLIRefusesBeforeSubmission(t *testing.T) {
	fixture := newMemberInputTestFixture(t)
	file := filepath.Join(filepath.Dir(fixture.path), "invalid bytes")
	if err := os.WriteFile(file, []byte{0xff}, 0o600); err != nil {
		t.Fatal(err)
	}
	twoLines := filepath.Join(filepath.Dir(fixture.path), "two newlines")
	if err := os.WriteFile(twoLines, []byte("pwd\n\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, message string
		args          []string
		code          int
	}{
		{"guard before stdin", "'cafleet member exec' is a Director-only command and member 2 is not the root Director of fleet 1; send the request to your Director.",
			[]string{"exec", "2", "--from-member-id", "2", "--file", "-"}, 1},
		{"prompt guard", "'cafleet member prompt' is a Director-only command and member 2 is not the root Director of fleet 1; send the request to your Director.",
			[]string{"prompt", "2", "--from-member-id", "2", "ask"}, 1},
		{"missing Director flag", "--from-member-id <DIRECTOR_MEMBER_ID>", []string{"prompt", "2", "ask"}, 2},
		{"nonpositive Director", "--from-member-id <DIRECTOR_MEMBER_ID>", []string{"exec", "2", "--from-member-id=0", "pwd"}, 2},
		{"own pane prompt", "cannot prompt the Director's own pane", []string{"prompt", "1", "--from-member-id=1", "ask"}, 1},
		{"own pane exec", "cannot exec in the Director's own pane", []string{"exec", "1", "--from-member-id=1", "pwd"}, 1},
		{"pending target", "member 3 has no pane yet (pending placement) — nothing to prompt.", []string{"prompt", "3", "--from-member-id=1", "ask"}, 1},
		{"prompt line break", "text must be one non-empty line without control characters.", []string{"prompt", "2", "--from-member-id=1", "first\nsecond"}, 2},
		{"exec inline final LF", "command must be one non-empty line without control characters.", []string{"exec", "2", "--from-member-id=1", "pwd\n"}, 2},
		{"exec invalid UTF-8 file", "file is not valid UTF-8.", []string{"exec", "2", "--from-member-id=1", "--file", file}, 1},
		{"exec strips at most one file line ending", "command must be one non-empty line without control characters.", []string{"exec", "2", "--from-member-id=1", "--file", twoLines}, 2},
		{"exec multiple sources", "cannot be used with", []string{"exec", "2", "--from-member-id=1", "pwd", "--file", "-"}, 2},
	} {
		t.Run(tc.name, func(t *testing.T) {
			unread := &memberInputUnread{t: t}
			got := fixture.invoke(unread, func(*sqlite3.Conn, lifecycle.InputSettings, broker.RunRecord, broker.Placement, lifecycle.SubmitInput, time.Time) (control.InputSubmission, error) {
				t.Fatal("invalid command reached native submission seam")
				return control.InputSubmission{}, nil
			}, append([]string{"member"}, tc.args...)...)
			if got.Status != tc.code || got.Stdout != "" || !strings.Contains(got.Stderr, tc.message) {
				t.Fatalf("refusal = %+v, want exit %d with %q", got, tc.code, tc.message)
			}
		})
	}
	if got := brokerScalar(t, fixture.conn, "SELECT count(*) FROM member_input_operations"); got != "0" {
		t.Fatalf("refused invocations created %s receipts", got)
	}
}

func TestMemberInputCLIRefusalRetainsReceiptContextAndCause(t *testing.T) {
	fixture := newMemberInputTestFixture(t)
	for _, verb := range []string{"prompt", "exec"} {
		t.Run(verb, func(t *testing.T) {
			var key string
			var inputID int64
			submit := func(_ *sqlite3.Conn, _ lifecycle.InputSettings, run broker.RunRecord, _ broker.Placement, request lifecycle.SubmitInput, _ time.Time) (control.InputSubmission, error) {
				key = request.OperationKey
				if verb == "prompt" {
					return control.InputSubmission{Status: "rejected", Stage: "zero_bytes", Reason: new("fixture refusal")}, nil
				}
				digest, err := broker.InputPayloadDigest(run.RunID, request.Kind, request.Literal)
				if err != nil {
					t.Fatal(err)
				}
				reservation, err := broker.ReserveInputWithProvenance(fixture.conn, run.Owner(), broker.NewInput{OperationKey: key, Kind: request.Kind, PayloadDigest: digest}, nil)
				if err != nil || !reservation.Inserted {
					t.Fatalf("runner reservation = %+v, %v", reservation, err)
				}
				inputID = reservation.Input.InputID
				row, err := broker.RecordInputUncertain(fixture.conn, run.Owner(), inputID, "short_write")
				if err != nil {
					t.Fatal(err)
				}
				delivery := row.Delivery()
				return control.InputSubmission{Status: "uncertain", Stage: "partial", InputID: new(inputID), Reason: new("short_write"), Delivery: &delivery}, nil
			}
			got := fixture.invoke(strings.NewReader(""), submit, "member", verb, "2", "--from-member-id", "1", "private literal", "--json")
			want := fmt.Sprintf("Error: prompt was not dispatched to member 2: fixture refusal\nrun_id=31 operation_key=%q\n", key)
			if verb == "exec" {
				want = fmt.Sprintf("Error: native command delivery to member 2 is uncertain: short_write (method=profile)\nrun_id=31 input_id=%d operation_key=%q\n", inputID, key)
			}
			if key == "" || got != (processObservation{Status: 1, Stderr: want}) {
				t.Fatalf("dispatch refusal = %+v, want exit 1 and %q", got, want)
			}
		})
	}
}

type memberInputUnread struct{ t *testing.T }

func (reader *memberInputUnread) Read([]byte) (int, error) {
	reader.t.Fatal("command read stdin before authorization and body checks")
	return 0, io.EOF
}

type memberInputTestFixture struct {
	conn      *sqlite3.Conn
	path, url string
	run       broker.RunRecord
}

func newMemberInputTestFixture(t *testing.T) memberInputTestFixture {
	t.Helper()
	short, err := os.MkdirTemp("/tmp", "cfmember-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(short) })
	root, err := filepath.EvalSymlinks(short)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(root, "registry.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	seedMemberCLI(t, conn)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	execBrokerSQL(t, conn, fmt.Sprintf(`INSERT INTO member_runs
	(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
	 status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
	VALUES(31,2,1,1,'claude',%s,%s,'/pending-artifacts','auto','starting',1,'creator',41001,'creator-test','incomplete');`,
		sqlite3.Quote(string(raw)), sqlite3.Quote(strings.Repeat("b", 64))))
	artifacts, err := artifact.CreateRunArtifacts(conn, 31, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { artifacts.Close() })
	execBrokerSQL(t, conn, `UPDATE member_runs SET status='running',owner_epoch=2,owner_kind='runner',owner_pid=41002,
	owner_start_identity='runner-test',runner_pid=41002,runner_start_identity='runner-test',child_pid=41003,child_start_identity='child-test',
	started_at='2027-01-01T00:00:00Z',last_health_at='2027-01-01T00:00:00Z' WHERE run_id=31;`)
	run, err := broker.GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	return memberInputTestFixture{conn: conn, path: path, url: "sqlite:///" + path, run: run}
}

func (fixture memberInputTestFixture) invoke(stdin io.Reader, submit memberInputSubmit, args ...string) processObservation {
	var stdout, stderr bytes.Buffer
	args = append([]string{"--database-url", fixture.url}, args...)
	status := runWithMemberInput(args, stdin, &stdout, &stderr, submit)
	return processObservation{Status: status, Stdout: stdout.String(), Stderr: stderr.String()}
}

func (fixture memberInputTestFixture) submit(t *testing.T, verb, literal, url, status string, calls *int) memberInputSubmit {
	t.Helper()
	return func(conn *sqlite3.Conn, settings lifecycle.InputSettings, run broker.RunRecord, placement broker.Placement, request lifecycle.SubmitInput, deadline time.Time) (control.InputSubmission, error) {
		(*calls)++
		identity, err := storage.ReadIdentity(conn)
		if err != nil || !identity.Same(fixture.run.DatabaseIdentity) || run.Owner() != fixture.run.Owner() ||
			placement.MuxPaneID == nil || *placement.MuxPaneID != "%2" || placement.CodingAgent != "claude" ||
			settings.DatabaseURL != url || settings.ExplicitDatabaseURL == nil || *settings.ExplicitDatabaseURL != url ||
			string(request.Kind) != verb || request.Literal != literal || !time.Now().Before(deadline) {
			t.Fatalf("submit target, selector, request or deadline differs: %+v, %+v, %v", settings, request, err)
		}
		nonce, ok := strings.CutPrefix(request.OperationKey, verb+":31:")
		if _, err := hex.DecodeString(nonce); err != nil || !ok || len(nonce) != 64 || strings.ToLower(nonce) != nonce {
			t.Fatalf("operation key = %q, want %s:31: followed by 64 lowercase hex bytes", request.OperationKey, verb)
		}
		digest, err := broker.InputPayloadDigest(run.RunID, request.Kind, literal)
		if err != nil {
			t.Fatal(err)
		}
		var reason *string
		if status == "queued" {
			reason = new("interaction_open")
		}
		reserved, err := broker.ReserveInputWithProvenance(fixture.conn, run.Owner(), broker.NewInput{OperationKey: request.OperationKey, Kind: request.Kind, PayloadDigest: digest}, reason)
		if err != nil || !reserved.Inserted {
			t.Fatalf("runner reservation = %+v, %v", reserved, err)
		}
		row, stage := reserved.Input, "zero_bytes"
		if status == "accepted" {
			row, err = broker.RecordInputState(fixture.conn, run.Owner(), row.InputID, "in_progress", "accepted")
			if err != nil {
				t.Fatal(err)
			}
			stage = "submitted"
		}
		delivery := row.Delivery()
		return control.InputSubmission{Status: status, Stage: stage, InputID: new(row.InputID), Reason: reason, Delivery: &delivery}, nil
	}
}
