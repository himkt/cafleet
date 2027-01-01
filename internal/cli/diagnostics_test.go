package cli

import (
	"bytes"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
)

func TestCLIParseDiagnostics(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		for _, tc := range []struct {
			name  string
			args  []string
			first []string
		}{
			{"message send missing sender", []string{"message", "send", "--to-member-id", "2", "hello"}, []string{"--from-member-id", "<FROM_MEMBER_ID>"}},
			{"member create missing body", []string{"member", "create", "--fleet-id", "1", "--name", "worker"}, []string{"PROMPT", "--file"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				got := fixture.run(t, tc.args...)
				first, _, _ := strings.Cut(got.Stderr, "\n")
				if got.Status != 2 || got.Stdout != "" || !strings.HasPrefix(first, "error: ") {
					t.Fatalf("expected usage failure on stderr: %s", got)
				}
				for _, word := range tc.first {
					if !strings.Contains(first, word) {
						t.Errorf("first diagnostic %q lacks %q", first, word)
					}
				}
			})
		}
		t.Run("root database selector missing value", func(t *testing.T) {
			got := fixture.run(t, "--database-url")
			first, _, _ := strings.Cut(got.Stderr, "\n")
			if got.Status != 2 || got.Stdout != "" || first != "error: invalid value '' for '--database-url <URL>'" {
				t.Fatalf("missing selector value: %s", got)
			}
		})
		t.Run("exec usage identifies the Director", func(t *testing.T) {
			got := fixture.run(t, "member", "exec", "2")
			_, suffix, found := strings.Cut(got.Stderr, "\nUsage: ")
			usage, _, _ := strings.Cut(suffix, "\n")
			if got.Status != 2 || got.Stdout != "" || !found || !strings.Contains(usage, "--from-member-id <DIRECTOR_MEMBER_ID>") {
				t.Fatalf("exec usage: %s", got)
			}
		})
	})
}

func TestCLIHelpRegistry(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		fleet := fixture.run(t, "fleet", "--help")
		if fleet.Status != 0 || fleet.Stderr != "" {
			t.Fatalf("fleet help: %s", fleet)
		}
		_, commands, _ := strings.Cut(fleet.Stdout, "\nCommands:\n")
		commands, _, _ = strings.Cut(commands, "\n\n")
		listed := make(map[string]bool)
		for line := range strings.SplitSeq(commands, "\n") {
			if fields := strings.Fields(line); len(fields) != 0 {
				listed[fields[0]] = true
			}
		}
		if !listed["list"] || !listed["show"] {
			t.Errorf("fleet help lacks list or show: %q", commands)
		}
		member := fixture.run(t, "member", "create", "--help")
		if member.Status != 0 || member.Stderr != "" {
			t.Fatalf("member create help: %s", member)
		}
		text := strings.Join(strings.Fields(member.Stdout), " ")
		for _, entry := range []string{
			"--description", "claude: default, manual, dontAsk, acceptEdits, auto, bypassPermissions, plan (default auto)",
			"codex: on-request, never, approve-for-me (default approve-for-me)", "opencode: cafleet, cafleet-ask (default cafleet-ask)",
		} {
			if !strings.Contains(text, entry) {
				t.Errorf("member create help lacks %q in %q", entry, text)
			}
		}
	})
}

func TestCLIExecRejectsEmptyFileAndLoneCR(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := fixture.database(t, "command-files")
		seedBrokerFleet(t, conn)
		for _, tc := range []struct{ name, body string }{{"empty", ""}, {"lone CR", "echo literal\r"}} {
			t.Run(tc.name, func(t *testing.T) {
				path := filepath.Join(fixture.root, "command.txt")
				if err := os.WriteFile(path, []byte(tc.body), 0o600); err != nil {
					t.Fatal(err)
				}
				fixture.check(t, processObservation{Status: 2, Stderr: "Error: command must be one non-empty line without control characters.\n"},
					"member", "exec", "2", "--from-member-id", "1", "--database-url", url, "--file", path)
			})
		}
		if count := brokerScalar(t, conn, "SELECT count(*) FROM member_input_operations"); count != "0" {
			t.Fatalf("invalid command files stored %s receipts", count)
		}
	})
}

func TestCLIMessageChecksStorageBeforeBodyBeforeSender(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		const name = "precedence"
		args := []string{"message", "send", "--from-member-id", "999", "--to-member-id", "998", "--database-url", fixture.url(name)}
		const blank = " \u2028"
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: no cafleet database; run 'cafleet setup'\n"}, append(args, blank)...)
		if _, err := os.Lstat(fixture.path(name)); !os.IsNotExist(err) {
			t.Fatalf("refused send changed the absent database: %v", err)
		}
		_, conn := fixture.database(t, name)
		fixture.check(t, processObservation{Status: 2, Stderr: "Error: text may not be empty.\n"}, append(args, blank)...)
		fixture.check(t, processObservation{Status: 1, Stderr: "Error: Sender member not found or not active: 999\n"}, append(args, "valid body")...)
		if count := brokerScalar(t, conn, "SELECT count(*) FROM messages"); count != "0" {
			t.Fatalf("failed sends stored %s messages", count)
		}
	})
}

func TestCLISetupRejectsInvalidHomeBeforeExplicitDatabase(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		for _, home := range []string{"", "relative"} {
			t.Run("HOME="+home, func(t *testing.T) {
				parent := filepath.Join(fixture.root, "databases", "new")
				args := []string{"setup", "--database-url", "sqlite:///" + filepath.Join(parent, "registry.db")}
				var got processObservation
				if fixture.reference == "" {
					t.Setenv("HOME", home)
					got = fixture.run(t, args...)
				} else {
					var stdout, stderr bytes.Buffer
					cmd := exec.CommandContext(t.Context(), fixture.reference, args...)
					cmd.Dir, cmd.Env = fixture.root, append(fixture.environment(), "HOME="+home)
					cmd.Stdout, cmd.Stderr = &stdout, &stderr
					if err := cmd.Run(); err != nil {
						var exit *exec.ExitError
						if !errors.As(err, &exit) {
							t.Fatal(err)
						}
					}
					got = processObservation{Status: cmd.ProcessState.ExitCode(), Stdout: stdout.String(), Stderr: stderr.String()}
				}
				if got.Status != 1 || got.Stdout != "" || !strings.Contains(got.Stderr, "HOME must be an absolute path") {
					t.Errorf("setup invalid HOME: %s", got)
				}
				if _, err := os.Lstat(parent); !os.IsNotExist(err) {
					t.Fatalf("setup touched explicit database parent: %v", err)
				}
			})
		}
	})
}

func TestCLIMessageStorageFailuresSuppressSuccess(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		t.Run("send without messages table", func(t *testing.T) {
			url, conn := fixture.database(t, "missing-table")
			seedBrokerFleet(t, conn)
			execBrokerSQL(t, conn, "DROP TABLE messages")
			got := fixture.run(t, append(brokerSendArgs(url), "hello", "--json")...)
			if got.Status != 1 || got.Stdout != "" || !strings.Contains(got.Stderr, "no such table: messages") {
				t.Errorf("failed send: %s", got)
			}
			if count := brokerScalar(t, conn, "SELECT count(*) FROM sqlite_schema WHERE name='messages'"); count != "0" {
				t.Fatalf("failed send recreated the messages table: count %s", count)
			}
			if count := brokerScalar(t, conn, "SELECT count(*) FROM members"); count != "2" {
				t.Fatalf("failed send changed the registry: member count %s", count)
			}
		})
		t.Run("show invalid stored UTF-8", func(t *testing.T) {
			url, conn := fixture.database(t, "bad-message")
			seedBrokerFleet(t, conn)
			execBrokerSQL(t, conn, `INSERT INTO messages(message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
VALUES(1,2,1,CAST(X'80' AS TEXT),'queued','`+brokerCLICreatedAt+`','private body')`)
			args := []string{"message", "show", "1", "--database-url", url}
			want := processObservation{Status: 1, Stderr: "Error: invalid stored value for messages.created_at: not valid UTF-8\n"}
			fixture.check(t, want, args...)
			fixture.check(t, want, append(args, "--json")...)
			if got := brokerScalar(t, conn, "SELECT hex(created_at) FROM messages WHERE message_id=1"); got != "80" {
				t.Fatalf("refused show changed stored bytes: %q", got)
			}
		})
	})
}

func TestCLICaptureClassifiesOutputFailure(t *testing.T) {
	fixture := brokerCLI{paritySandbox: newParitySandbox(t)}
	for _, entry := range fixture.environment() {
		key, value, _ := strings.Cut(entry, "=")
		t.Setenv(key, value)
	}
	pane := newPaneCLIFixture(t, fixture)
	t.Setenv("PATH", pane.bin)
	t.Setenv("CAFLEET_TEST_PANE_ARGV", pane.log)
	t.Setenv("CAFLEET_TEST_PANE_MODE", "valid")
	for _, tc := range []struct {
		name   string
		result error
		want   processObservation
	}{
		{"broken pipe", syscall.EPIPE, processObservation{}},
		{"permanent failure", errors.New("output unavailable"), processObservation{Status: 1, Stderr: "Error: failed to write output: output unavailable\n"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := os.WriteFile(pane.log, nil, 0o600); err != nil {
				t.Fatal(err)
			}
			var stderr bytes.Buffer
			var offered []string
			writer := memberCreateTestWriter(func(p []byte) (int, error) {
				offered = append(offered, string(p))
				return 0, tc.result
			})
			status := Run([]string{"--database-url", pane.database, "member", "capture", "2", "--lines", "2"}, writer, &stderr)
			if status != tc.want.Status || stderr.String() != tc.want.Stderr || len(offered) != 1 || offered[0] != "雪\n緑" {
				t.Fatalf("capture output fault: status %d, stderr %q, writes %q", status, stderr.String(), offered)
			}
			pane.checkCalls(t, []string{"-S", pane.server, "capture-pane", "-p", "-e", "-t", "%2", "-S", "-1002"})
			pane.checkReadOnly(t)
		})
	}
}
