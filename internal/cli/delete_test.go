package cli

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestDeleteCLIParseRefusesInvalidArgumentsBeforeLookup(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		const help = "\n\nFor more information, try '--help'.\n"
		for _, tc := range []struct {
			name, diagnostic string
			args             []string
		}{
			{"missing member", "the following required arguments were not provided: <MEMBER_ID>\n\nUsage: cafleet member delete <MEMBER_ID>", []string{"member", "delete"}},
			{"invalid member", "invalid value 'bad' for '<MEMBER_ID>': invalid digit found in string", []string{"member", "delete", "bad"}},
			{"overflowing member", "invalid value '9223372036854775808' for '<MEMBER_ID>': number too large to fit in target type", []string{"member", "delete", "9223372036854775808"}},
			{"repeated JSON", "the argument '--json' cannot be used multiple times\n\nUsage: cafleet member delete [OPTIONS] <MEMBER_ID>", []string{"member", "delete", "1", "--json", "--json"}},
			{"missing fleet after JSON", "the following required arguments were not provided: <FLEET_ID>\n\nUsage: cafleet fleet delete --json <FLEET_ID>", []string{"fleet", "delete", "--json"}},
			{"extra fleet ID", "unexpected argument '2' found\n\nUsage: cafleet fleet delete [OPTIONS] <FLEET_ID>", []string{"fleet", "delete", "1", "2"}},
			{"valued JSON flag", "unexpected value 'true' for '--json' found; no more were expected\n\nUsage: cafleet fleet delete --json <FLEET_ID>", []string{"fleet", "delete", "--json=true", "1"}},
			{"member delete has no sender assertion", "unexpected argument '--from-member-id' found\n\n  tip: to pass '--from-member-id' as a value, use '-- --from-member-id'\n\nUsage: cafleet member delete <MEMBER_ID>", []string{"member", "delete", "1", "--from-member-id", "1"}},
			{"fleet delete has no sender assertion", "unexpected argument '--from-member-id' found\n\n  tip: to pass '--from-member-id' as a value, use '-- --from-member-id'\n\nUsage: cafleet fleet delete <FLEET_ID>", []string{"fleet", "delete", "1", "--from-member-id", "1"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, processObservation{Status: 2, Stderr: "error: " + tc.diagnostic + help},
					append([]string{"--database-url", fixture.url("must-not-open")}, tc.args...)...)
			})
		}
		if _, err := os.Stat(fixture.path("must-not-open")); !os.IsNotExist(err) {
			t.Fatalf("invalid delete arguments opened or created a database: %v", err)
		}
	})
}

func TestDeleteCLIRefusesMissingTargetsAndRootDirector(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		deleteCLIIsolateMux(t, fixture.root)
		db, conn := fixture.database(t, "delete-refusals")
		deleteCLISeedPending(t, conn)
		for _, tc := range []struct {
			name, stderr string
			args         []string
		}{
			{"root Director", "cannot deregister the root Director; use 'cafleet fleet delete' instead", []string{"member", "delete", "1", "--json"}},
			{"missing member", "Member 99 not found", []string{"member", "delete", "99"}},
			{"inactive member", "Member 4 not found", []string{"member", "delete", "4"}},
			{"signed member ID after delimiter", "Member -1 not found", []string{"member", "delete", "--", "-1"}},
			{"missing fleet", "fleet '99' not found.", []string{"fleet", "delete", "99", "--json"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, processObservation{Status: 1, Stderr: "Error: " + tc.stderr + "\n"},
					append([]string{"--database-url", db}, tc.args...)...)
			})
		}
		if active := brokerScalar(t, conn, `SELECT count(*) FROM members WHERE status='active'`); active != "3" {
			t.Fatalf("refused deletes changed the active registry: %s active members", active)
		}
		if retained := brokerScalar(t, conn, `SELECT count(*) FROM member_placements`); retained != "4" {
			t.Fatalf("refused deletes changed registered placements: %s rows", retained)
		}
	})
}

func TestMemberDeleteCLIRendersPendingOutcomeAndUsesDeepestDatabase(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		deleteCLIIsolateMux(t, fixture.root)
		alternate, untouched := fixture.database(t, "other-registry")
		deleteCLISeedPending(t, untouched)
		for _, tc := range []struct{ name, flag, stdout string }{
			{"member-text", "", "Member deleted.\n  member_id: 3\n  pane_id:   (pending — no pane)\n"},
			{"member-json", "--json", `{"member_id":3,"pane_status":"(pending — no pane)"}` + "\n"},
		} {
			t.Run(tc.name, func(t *testing.T) {
				db, selected := fixture.database(t, tc.name)
				deleteCLISeedPending(t, selected)
				args := []string{"--database-url", alternate, "member", "delete", "3", "--database-url", db}
				if tc.flag != "" {
					args = append(args, tc.flag)
				}
				fixture.check(t, processObservation{Stdout: tc.stdout}, args...)
				if status := brokerScalar(t, selected, "SELECT status FROM members WHERE member_id=3"); status != "deregistered" {
					t.Fatalf("selected registry status = %q, want deregistered", status)
				}
				if count := brokerScalar(t, selected, "SELECT count(*) FROM member_placements WHERE member_id=3"); count != "0" {
					t.Fatalf("deleted member retained %s placements", count)
				}
				if status := brokerScalar(t, untouched, "SELECT status FROM members WHERE member_id=3"); status != "active" {
					t.Fatalf("ancestor registry status = %q, want active", status)
				}
			})
		}
	})
}

func TestFleetDeleteCLIRendersSortedOrdinaryOutcomesAndEmptyReplay(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		deleteCLIIsolateMux(t, fixture.root)
		for _, tc := range []struct{ name, flag, stdout string }{
			{"fleet-text", "", "Deleted fleet 1. Deregistered 3 members.\n  member 2: (pending — no pane)\n  member 3: (pending — no pane)\n"},
			{"fleet-json", "--json", `{"fleet_id":1,"deregistered_count":3,"members":[{"member_id":2,"pane_status":"(pending — no pane)"},{"member_id":3,"pane_status":"(pending — no pane)"}]}` + "\n"},
		} {
			t.Run(tc.name, func(t *testing.T) {
				db, conn := fixture.database(t, tc.name)
				deleteCLISeedPending(t, conn)
				args := []string{"fleet", "delete", "1", "--database-url", db}
				if tc.flag != "" {
					args = append(args, tc.flag)
				}
				fixture.check(t, processObservation{Stdout: tc.stdout}, args...)
				deletedAt := brokerScalar(t, conn, "SELECT COALESCE(deleted_at,'') FROM fleets WHERE fleet_id=1")
				if deletedAt == "" {
					t.Fatal("successful fleet deletion did not archive the fleet")
				}
				fixture.check(t, processObservation{Stdout: "{\"fleet_id\":1,\"deregistered_count\":0,\"members\":[]}\n"}, "fleet", "delete", "1", "--database-url", db, "--json")
				if after := brokerScalar(t, conn, "SELECT deleted_at FROM fleets WHERE fleet_id=1"); after != deletedAt {
					t.Fatalf("repeat changed archive timestamp from %q to %q", deletedAt, after)
				}
				if active := brokerScalar(t, conn, `SELECT count(*) FROM members WHERE status='active'`); active != "0" {
					t.Fatalf("fleet delete left %s active members", active)
				}
				if text := brokerScalar(t, conn, "SELECT text FROM messages WHERE message_id=1"); text != "queued activity" {
					t.Fatalf("fleet delete changed message history: %q", text)
				}
			})
		}
	})
}

func TestMemberDeleteCLIRefusesMovedPaneAndRendersCloseWithWarning(t *testing.T) {
	fixture := brokerCLI{paritySandbox: newParitySandbox(t)}
	for _, entry := range fixture.environment() {
		key, value, _ := strings.Cut(entry, "=")
		t.Setenv(key, value)
	}
	db, conn := fixture.database(t, "delete-pane")
	seedMemberCLI(t, conn)
	bin, server, log := filepath.Join(fixture.root, "bin"), filepath.Join(fixture.root, "fake-server.sock"), filepath.Join(fixture.root, "delete.log")
	execBrokerSQL(t, conn, "UPDATE member_placements SET mux_server="+sqlite3.Quote(server))
	if err := os.Mkdir(bin, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(bin, "tmux"), []byte(deleteCLIMuxStub), 0o700); err != nil {
		t.Fatal(err)
	}
	deleteCLIIsolateMux(t, bin)
	t.Setenv("CAFLEET_TEST_DELETE_SERVER", server)
	t.Setenv("CAFLEET_TEST_DELETE_LOG", log)
	t.Setenv("CAFLEET_TEST_DELETE_WINDOW", "@99")
	args := []string{"member", "delete", "2", "--database-url", db, "--json"}
	fixture.check(t, processObservation{Status: 1, Stderr: "Error: pane %2 could not be closed: pane %2 has changed placement in window @2. Verify with 'cafleet doctor'.\n"}, args...)
	if calls, err := os.ReadFile(log); err != nil || string(calls) != "display-message\n" {
		t.Fatalf("moved pane performed unexpected calls: %q, %v", calls, err)
	}
	if status := brokerScalar(t, conn, "SELECT status FROM members WHERE member_id=2"); status != "active" {
		t.Fatalf("refused close changed member status: %q", status)
	}
	t.Setenv("CAFLEET_TEST_DELETE_WINDOW", "@2")
	got := fixture.run(t, args...)
	const wantJSON = `{"member_id":2,"pane_status":"%2 (killed)"}` + "\n"
	const warning = "Member 2 was deregistered. Layout restoration failed for window @2: "
	if got.Status != 0 || got.Stdout != wantJSON || !strings.HasPrefix(got.Stderr, warning) || !strings.Contains(got.Stderr, "injected layout failure") {
		t.Fatalf("confirmed close with warning: %s", got)
	}
	if calls, err := os.ReadFile(log); err != nil || string(calls) != "display-message\ndisplay-message\nkill-pane\nlist-panes\n" {
		t.Fatalf("unexpected calls across refused and confirmed close: %q, %v", calls, err)
	}
	if status := brokerScalar(t, conn, "SELECT status FROM members WHERE member_id=2"); status != "deregistered" {
		t.Fatalf("confirmed close left member status %q", status)
	}
}

const deleteCLIMuxStub = `#!/bin/sh
if [ "$1" != '-S' ] || [ "$2" != "$CAFLEET_TEST_DELETE_SERVER" ]; then
  printf 'unexpected server\n' >&2
  exit 12
fi
printf '%s\n' "$3" >> "$CAFLEET_TEST_DELETE_LOG"
case "$3" in
  display-message) printf 'fixture|%s|%%2\n' "$CAFLEET_TEST_DELETE_WINDOW" ;;
  kill-pane) exit 0 ;;
  list-panes) printf 'injected layout failure\n' >&2; exit 9 ;;
  *) printf 'unexpected stub command\n' >&2; exit 12 ;;
esac
`

func deleteCLISeedPending(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	seedMemberCLI(t, conn)
	execBrokerSQL(t, conn, "UPDATE member_placements SET mux_window_id=NULL,mux_window_name=NULL,mux_pane_id=NULL")
}

func deleteCLIIsolateMux(t *testing.T, path string) {
	t.Helper()
	t.Setenv("PATH", path)
	t.Setenv("TMUX", "")
	t.Setenv("HERDR_ENV", "")
}
