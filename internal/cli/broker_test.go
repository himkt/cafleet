package cli

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const brokerCLICreatedAt = "2027-01-01T00:00:00.000000+00:00"
const brokerCLIDeletedAt = "2027-01-01T00:00:02.000000+00:00"

func TestBrokerCLIFleetViewsAndDatabasePrecedence(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		primary, conn := fixture.database(t, "primary")
		empty, _ := fixture.database(t, "empty")
		missing := fixture.url("missing")
		seedBrokerFleet(t, conn)
		execBrokerSQL(t, conn, `
INSERT INTO fleets(fleet_id,name,created_at,deleted_at) VALUES
  (2,'beta','`+brokerCLICreatedAt+`',NULL), (3,'archived','`+brokerCLICreatedAt+`','`+brokerCLIDeletedAt+`');
INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
  (3,2,'director','active','`+brokerCLICreatedAt+`'), (4,3,'old-director','inactive','`+brokerCLICreatedAt+`');
UPDATE fleets SET director_member_id=3 WHERE fleet_id=2;
UPDATE fleets SET director_member_id=4 WHERE fleet_id=3;`)
		listJSON := `[{"fleet_id":2,"name":"beta","created_at":"` + brokerCLICreatedAt + `","director_member_id":3,"member_count":1},` +
			`{"fleet_id":1,"name":"alpha","created_at":"` + brokerCLICreatedAt + `","director_member_id":1,"member_count":2}]` + "\n"
		listText := "FLEET_ID DIRECTOR NAME MEMBERS CREATED_AT\n2 3 beta 1 " + brokerCLICreatedAt + "\n1 1 alpha 2 " + brokerCLICreatedAt + "\n"
		for _, tc := range []struct {
			name string
			args []string
			want processObservation
		}{
			{"root", []string{"--database-url", primary, "fleet", "list"}, processObservation{Stdout: listText}},
			{"group overrides root", []string{"--database-url", missing, "fleet", "--database-url", primary, "list", "--json"}, processObservation{Stdout: listJSON}},
			{"leaf overrides group and root", []string{"--database-url", missing, "fleet", "--database-url", empty, "list", "--database-url", primary, "--json"}, processObservation{Stdout: listJSON}},
			{"current JSON", []string{"fleet", "show", "1", "--database-url", primary, "--json"}, processObservation{Stdout: `{"fleet_id":1,"name":"alpha","created_at":"` + brokerCLICreatedAt + `","deleted_at":null,"director_member_id":1}` + "\n"}},
			{"deleted text", []string{"fleet", "show", "3", "--database-url", primary}, processObservation{Stdout: "fleet_id: 3\nname: archived\ncreated_at: " + brokerCLICreatedAt + "\ndeleted_at: " + brokerCLIDeletedAt + "\n"}},
			{"empty text", []string{"fleet", "list", "--database-url", empty}, processObservation{Stdout: "No fleets found.\n"}},
			{"empty JSON", []string{"fleet", "list", "--json", "--database-url", empty}, processObservation{Stdout: "[]\n"}},
			{"unknown fleet", []string{"fleet", "show", "9", "--database-url", primary}, processObservation{Status: 1, Stderr: "Error: fleet '9' not found.\n"}},
			{"missing database", []string{"fleet", "list", "--database-url", missing}, processObservation{Status: 1, Stderr: "Error: no cafleet database; run 'cafleet setup'\n"}},
		} {
			t.Run(tc.name, func(t *testing.T) { fixture.check(t, tc.want, tc.args...) })
		}
		if _, err := os.Stat(fixture.path("missing")); !os.IsNotExist(err) {
			t.Fatalf("missing database after dispatch: %v", err)
		}
	})
}

func TestBrokerCLIMessageSendAndShowPreserveBody(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := fixture.database(t, "registry")
		seedBrokerFleet(t, conn)
		prefix := strings.Repeat("界", 200)
		body := prefix + "  日本語 <tag>\n\"quoted\"\n"
		file := filepath.Join(fixture.root, "message.txt")
		if err := os.WriteFile(file, []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
		for _, tc := range []struct {
			id      int
			body    string
			display string
			args    []string
		}{
			{1, body, prefix + "…", []string{"--file", file, "--json"}},
			{2, "inline <body>", "inline <body>", []string{"inline <body>"}},
		} {
			args := append(brokerSendArgs(url), tc.args...)
			got := fixture.run(t, args...)
			if got.Status != 0 || got.Stderr != "" {
				t.Fatalf("message send %d: %s", tc.id, got)
			}
			stamp := brokerScalar(t, conn, fmt.Sprintf(`SELECT created_at FROM messages
WHERE message_id=%d AND from_member_id=2 AND to_member_id=1 AND status_state='queued' AND status_timestamp=created_at`, tc.id))
			if _, err := time.Parse("2006-01-02T15:04:05.000000+00:00", stamp); err != nil {
				t.Fatal(err)
			}
			if stored := brokerScalar(t, conn, fmt.Sprintf("SELECT text FROM messages WHERE message_id=%d", tc.id)); stored != tc.body {
				t.Fatalf("stored message %d = %q, want %q", tc.id, stored, tc.body)
			}
			metadata := fmt.Sprintf(`{"message":{"message_id":%d,"from_member_id":2,"to_member_id":1,"created_at":%q,"status_state":"queued","status_timestamp":%q,"text":%s`, tc.id, stamp, stamp, strconv.Quote(tc.body))
			header := fmt.Sprintf("[%d | from:2 | %s]", tc.id, stamp)
			want := metadata + "}}\n"
			if tc.id == 2 {
				want = "Message sent.\n" + header + "\n"
			}
			if got.Stdout != want {
				t.Fatalf("message send %d stdout = %q, want %q", tc.id, got.Stdout, want)
			}
			show := []string{"message", "show", strconv.Itoa(tc.id), "--database-url", url}
			fixture.check(t, processObservation{Stdout: metadata + ",\"event_id\":null}}\n"}, append(show, "--json")...)
			fixture.check(t, processObservation{Stdout: header + "\n" + tc.display + "\n"}, show...)
		}
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: Message 99 not found\n"}, "message", "show", "99", "--database-url", url)
	})
}

func TestBrokerCLIBadArgumentsAndBodyLeaveNoMessages(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := fixture.database(t, "registry")
		seedBrokerFleet(t, conn)
		badFile := filepath.Join(fixture.root, "invalid-utf8.txt")
		if err := os.WriteFile(badFile, []byte{0xff}, 0o600); err != nil {
			t.Fatal(err)
		}
		const hint = "\n\nFor more information, try '--help'.\n"
		const repeatedFlag = "error: the argument '--database-url <URL>' cannot be used multiple times\n\nUsage: cafleet "
		const sendUsage = "\n\nUsage: cafleet message send --from-member-id <FROM_MEMBER_ID> --to-member-id <TO_MEMBER_ID> --database-url <URL> <TEXT|--file <PATH>>"
		repeated := []string{"--database-url", url, "--database-url", url}
		for _, tc := range []struct {
			name string
			args []string
			want processObservation
		}{
			{"duplicate root", append(repeated, "fleet", "list"), processObservation{Status: 2, Stderr: repeatedFlag + "[OPTIONS] <COMMAND>" + hint}},
			{"duplicate group", append(append([]string{"fleet"}, repeated...), "list"), processObservation{Status: 2, Stderr: repeatedFlag + "fleet [OPTIONS] <COMMAND>" + hint}},
			{"duplicate leaf", append([]string{"fleet", "list"}, repeated...), processObservation{Status: 2, Stderr: repeatedFlag + "fleet list [OPTIONS]" + hint}},
			{"invalid fleet ID", []string{"fleet", "show", "nope", "--database-url", url}, processObservation{Status: 2, Stderr: "error: invalid value 'nope' for '<FLEET_ID>': invalid digit found in string" + hint}},
			{"missing body", brokerSendArgs(url), processObservation{Status: 2, Stderr: "error: the following required arguments were not provided: <TEXT|--file <PATH>>" + sendUsage + hint}},
			{"two body sources", append(brokerSendArgs(url), "--file", badFile, "inline"), processObservation{Status: 2, Stderr: "error: the argument '--file <PATH>' cannot be used with '[TEXT]'" + sendUsage + hint}},
			{"blank inline body", append(brokerSendArgs(url), " \t\n"), processObservation{Status: 2, Stderr: "Error: text may not be empty.\n"}},
			{"invalid UTF-8 file", append(brokerSendArgs(url), "--file", badFile), processObservation{Status: 1, Stderr: "Error: --file " + badFile + ": file is not valid UTF-8.\n"}},
		} {
			t.Run(tc.name, func(t *testing.T) { fixture.check(t, tc.want, tc.args...) })
		}
		if count := brokerScalar(t, conn, "SELECT count(*) FROM messages"); count != "0" {
			t.Fatalf("invalid invocations stored %s messages", count)
		}
	})
}

func TestBrokerCLIMessageShowRejectsUnexpectedEventLink(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := fixture.database(t, "registry")
		seedBrokerFleet(t, conn)
		execBrokerSQL(t, conn, `
INSERT INTO messages(message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
VALUES(1,2,1,'`+brokerCLICreatedAt+`','queued','`+brokerCLICreatedAt+`','unexpected linkage');
INSERT INTO member_runs(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,
runtime_path,resolved_mode,status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
VALUES(1,2,1,1,'codex',json_object('canonical_path','/unrelated.db','instance_id',lower(hex(zeroblob(16))),
'device',0,'inode',1),lower(hex(zeroblob(32))),'/unused-runtime','approve-for-me','running',1,'runner',1,'fixture','complete');
INSERT INTO member_runtime_events(event_id,run_id,event_seq,kind,observed_at,payload_json,message_id)
VALUES(1,1,1,'runner_degraded','`+brokerCLICreatedAt+`','{}',1);`)
		fixture.check(t, processObservation{
			Status: 1, Stderr: "Error: invalid stored value for member_runs.database_identity_json: event run belongs to a different database\n",
		}, "message", "show", "1", "--database-url", url, "--json")
		if text := brokerScalar(t, conn, "SELECT text FROM messages WHERE message_id=1"); text != "unexpected linkage" {
			t.Fatalf("rejected show changed stored body: %q", text)
		}
	})
}

type brokerCLI struct {
	paritySandbox
	reference string
}

func withBrokerCLI(t *testing.T, run func(*testing.T, brokerCLI)) {
	t.Helper()
	if reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE"); ok {
		t.Run("Rust", func(t *testing.T) {
			if !filepath.IsAbs(reference) {
				t.Fatalf("CAFLEET_RUST_REFERENCE must be an absolute executable path: %q", reference)
			}
			run(t, brokerCLI{paritySandbox: newParitySandbox(t), reference: reference})
		})
	}
	t.Run("Go", func(t *testing.T) {
		fixture := brokerCLI{paritySandbox: newParitySandbox(t)}
		for _, entry := range fixture.environment() {
			key, value, _ := strings.Cut(entry, "=")
			t.Setenv(key, value)
		}
		run(t, fixture)
	})
}

func (f brokerCLI) path(name string) string {
	return filepath.Join(f.root, "databases", name+".db")
}

func (f brokerCLI) url(name string) string { return "sqlite:///" + f.path(name) }

func (f brokerCLI) database(t *testing.T, name string) (string, *sqlite3.Conn) {
	t.Helper()
	conn, err := storage.Open(f.path(name))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	if err := storage.Initialize(conn); err != nil {
		t.Fatal(err)
	}
	return f.url(name), conn
}

func (f brokerCLI) check(t *testing.T, want processObservation, args ...string) {
	t.Helper()
	if got := f.run(t, args...); got != want {
		t.Fatalf("%q\n got %s\nwant %s", args, got, want)
	}
}

func (f brokerCLI) run(t *testing.T, args ...string) processObservation {
	t.Helper()
	var stdout, stderr bytes.Buffer
	if f.reference == "" {
		status := Run(args, &stdout, &stderr)
		return processObservation{Status: status, Stdout: stdout.String(), Stderr: stderr.String()}
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, f.reference, args...)
	cmd.Dir, cmd.Env = f.root, f.environment()
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		var exited *exec.ExitError
		if !errors.As(err, &exited) || exited.ExitCode() < 0 {
			t.Fatalf("Rust CLI: %v, stdout %q, stderr %q", err, stdout.String(), stderr.String())
		}
		return processObservation{Status: exited.ExitCode(), Stdout: stdout.String(), Stderr: stderr.String()}
	}
	return processObservation{Stdout: stdout.String(), Stderr: stderr.String()}
}

func brokerSendArgs(url string) []string {
	return []string{"message", "send", "--from-member-id", "2", "--to-member-id", "1", "--database-url", url}
}

func seedBrokerFleet(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	execBrokerSQL(t, conn, `
INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'alpha','`+brokerCLICreatedAt+`');
INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
  (1,1,'director','active','`+brokerCLICreatedAt+`'), (2,1,'member','active','`+brokerCLICreatedAt+`');
UPDATE fleets SET director_member_id=1 WHERE fleet_id=1;`)
}

func execBrokerSQL(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func brokerScalar(t *testing.T, conn *sqlite3.Conn, sql string) string {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if !stmt.Step() {
		t.Fatalf("no row for %s: %v", sql, stmt.Err())
	}
	value := stmt.ColumnText(0)
	if stmt.Step() || stmt.Err() != nil {
		t.Fatalf("expected a single row for %s: %v", sql, stmt.Err())
	}
	return value
}
