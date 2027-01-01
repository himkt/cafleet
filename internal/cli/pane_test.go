package cli

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

func TestPaneCLICaptureReturnsExactTextAndJSON(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		pane := newPaneCLIFixture(t, fixture)
		for _, tc := range []struct {
			name, mode, content, depth string
			args                       []string
			json                       bool
		}{
			{"default text", "valid", "older\n雪\n緑", "-1020", nil, false},
			{"trimmed text", "valid", "雪\n緑", "-1002", []string{"--lines", "2"}, false},
			{"empty capture", "empty", "", "-1002", []string{"--lines", "2"}, false},
			{"ANSI JSON", "valid", "old\r\x1b[31m雪\x1b[0m\nold\r緑", "-1002", []string{"--lines", "2", "--ansi", "--json"}, true},
			{"clean JSON", "valid", "雪\n緑", "-1002", []string{"--lines", "2", "--json"}, true},
		} {
			t.Run(tc.name, func(t *testing.T) {
				before := time.Now().Add(-time.Second)
				got := pane.run(t, tc.mode, append([]string{"capture", "2"}, tc.args...)...)
				if got.Status != 0 || got.Stderr != "" {
					t.Fatal(got)
				}
				if tc.json {
					var fields struct {
						CapturedAt string `json:"captured_at"`
					}
					if err := json.Unmarshal([]byte(got.Stdout), &fields); err != nil {
						t.Fatal(err)
					}
					stamp, err := time.Parse("2006-01-02T15:04:05.000000+00:00", fields.CapturedAt)
					if err != nil || stamp.Before(before) || stamp.After(time.Now().Add(time.Second)) {
						t.Fatalf("capture timestamp = %q, %v", fields.CapturedAt, err)
					}
					content, err := json.Marshal(tc.content)
					if err != nil {
						t.Fatal(err)
					}
					want := fmt.Sprintf("{\"member_id\":2,\"pane_id\":\"%%2\",\"lines\":2,\"content\":%s,\"captured_at\":%q,\"content_sha256\":\"%x\"}\n", content, fields.CapturedAt, sha256.Sum256([]byte(tc.content)))
					if got.Stdout != want {
						t.Fatalf("capture JSON = %q, want %q", got.Stdout, want)
					}
				} else if got.Stdout != tc.content {
					t.Fatalf("capture text = %q, want %q", got.Stdout, tc.content)
				}
				pane.checkCalls(t, []string{"-S", pane.server, "capture-pane", "-p", "-e", "-t", "%2", "-S", tc.depth})
			})
		}
	})
}

func TestPaneCLIPressPreservesExplicitKeyOrderAndAcknowledgesTarget(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		pane := newPaneCLIFixture(t, fixture)
		for _, tc := range []struct{ flag, output string }{
			{"", "Acknowledged keys for member 2 (%2).\n"},
			{"--json", "{\"member_id\":2,\"pane_id\":\"%2\",\"keys\":[\"-\",\"+\",\";\",\"Ctrl+a\",\"Tab\",\"Shift+Tab\",\"F12\"],\"status\":\"acknowledged\"}\n"},
		} {
			args := []string{"press", "2", "--from-member-id=1"}
			if tc.flag != "" {
				args = append(args, tc.flag)
			}
			args = append(args, "--", "-", "+", ";", "Ctrl+A", "tAb", "sHift+taB", "f12")
			if got := pane.run(t, "valid", args...); got != (processObservation{Stdout: tc.output}) {
				t.Fatalf("press %q: %s", tc.flag, got)
			}
			pane.checkCalls(t, pane.targetCheck(), []string{"-S", pane.server, "send-keys", "-t", "%2", "0x2d", "0x2b", "0x3b", "C-a", "Tab", "BTab", "F12"})
		}
		pane.checkReadOnly(t)
	})
}

func TestPaneCLIPreDispatchRefusalsHaveNoNativeCalls(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		pane := newPaneCLIFixture(t, fixture)
		for _, tc := range []struct {
			name, stderr string
			args         []string
		}{
			{"non-Director", "Error: 'cafleet member press' is a Director-only command and member 2 is not the root Director of fleet 1; send the request to your Director.\n", []string{"press", "2", "--from-member-id", "2", "Tab"}},
			{"Director pane", "Error: cannot press keys in the Director's own pane\nkeys were not dispatched to member 1.\n", []string{"press", "1", "--from-member-id", "1", "Tab"}},
			{"pending press", "Error: member 3 has no pane yet (pending placement) — nothing to press.\nkeys were not dispatched to member 3.\n", []string{"press", "3", "--from-member-id", "1", "Tab"}},
			{"pending capture", "Error: member 3 has no pane yet (pending placement) — nothing to capture.\n", []string{"capture", "3"}},
			{"nonpositive lines", "Error: capture failed: capture_pane: lines must be positive, got 0\n", []string{"capture", "2", "--lines", "0"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				pane.check(t, "valid", processObservation{Status: 1, Stderr: tc.stderr}, tc.args...)
				pane.checkCalls(t)
			})
		}
		pane.checkReadOnly(t)
	})
}

func TestPaneCLIDistinguishesTargetRefusalFromStartedPressFailure(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		pane := newPaneCLIFixture(t, fixture)
		send := []string{"-S", pane.server, "send-keys", "-t", "%2", "Tab"}
		press := []string{"press", "2", "--from-member-id", "1", "Tab"}
		pane.check(t, "moved", processObservation{Status: 1, Stderr: "Error: press target context does not match the recorded placement\nkeys were not dispatched to member 2.\n"}, press...)
		pane.checkCalls(t, pane.targetCheck())
		pane.check(t, "refuse-send", processObservation{Status: 1, Stderr: "Error: tmux command failed: tmux " + strings.Join(send, " ") +
			"\nstderr: stub send rejected\nkey delivery to member 2 is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry.\n"}, press...)
		pane.checkCalls(t, pane.targetCheck(), send)
		capture := []string{"-S", pane.server, "capture-pane", "-p", "-e", "-t", "%2", "-S", "-1002"}
		pane.check(t, "refuse-capture", processObservation{Status: 1, Stderr: "Error: capture failed: tmux command failed: tmux " + strings.Join(capture, " ") + "\nstderr: stub capture rejected\n"}, "capture", "2", "--lines", "2")
		pane.checkCalls(t, capture)
		pane.checkReadOnly(t)
	})
}

func TestPaneCLIRejectsInvalidPressAndCaptureArguments(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		pane := newPaneCLIFixture(t, fixture)
		const hint = "\n\nFor more information, try '--help'.\n"
		const usage = "cafleet member press --from-member-id <DIRECTOR_MEMBER_ID> <MEMBER_ID> <KEY>..."
		const optionsUsage = "cafleet member press [OPTIONS] --from-member-id <DIRECTOR_MEMBER_ID> <MEMBER_ID> <KEY>..."
		tooMany := []string{"press", "2", "--from-member-id", "1"}
		for range 65 {
			tooMany = append(tooMany, "a")
		}
		for _, tc := range []struct {
			name, stderr string
			args         []string
		}{
			{"missing keys", "error: the following required arguments were not provided: <KEY>...\n\nUsage: " + usage + hint, []string{"press", "2", "--from-member-id", "1"}},
			{"too many keys", "error: unexpected value 'a' for '<KEY>...' found; no more were expected\n\nUsage: " + optionsUsage + hint, tooMany},
			{"invalid member ID", "error: invalid value '0' for '<MEMBER_ID>': 0 is not in 1..9223372036854775807" + hint, []string{"press", "0", "--from-member-id", "1", "Tab"}},
			{"invalid Director ID", "error: invalid value '0' for '--from-member-id <DIRECTOR_MEMBER_ID>': 0 is not in 1..9223372036854775807" + hint, []string{"press", "2", "--from-member-id", "0", "Tab"}},
			{"invalid key", "Error: invalid press key at position 2: \"F13\"\n", []string{"press", "2", "--from-member-id", "1", "Tab", "F13"}},
			{"invalid capture line count", "error: invalid value 'nope' for '--lines <LINES>': invalid digit found in string" + hint, []string{"capture", "2", "--lines", "nope"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				pane.check(t, "valid", processObservation{Status: 2, Stderr: tc.stderr}, tc.args...)
				pane.checkCalls(t)
			})
		}
	})
}

const paneCLIExecutable = `#!/bin/sh
printf '%s\000' "$@" >> "$CAFLEET_TEST_PANE_ARGV"
printf '\n' >> "$CAFLEET_TEST_PANE_ARGV"
case "$3" in
  capture-pane)
    case "$CAFLEET_TEST_PANE_MODE" in
      empty) printf '\033[0m\n' ;;
      refuse-capture) printf 'stub capture rejected\n' >&2; exit 7 ;;
      *) printf 'older\nold\r\033[31m雪\033[0m\nold\r緑\n\033[0m\n' ;;
    esac ;;
  display-message)
    if [ "$CAFLEET_TEST_PANE_MODE" = moved ]; then
      printf '%%2|@99|fixture\n'
    else
      printf '%%2|@2|fixture\n'
    fi ;;
  send-keys)
    if [ "$CAFLEET_TEST_PANE_MODE" = refuse-send ]; then
      printf 'stub send rejected\n' >&2; exit 9
    fi ;;
  *) printf 'unexpected stub command\n' >&2; exit 12 ;;
esac
`

type paneCLIFixture struct {
	brokerCLI
	database, bin, server, log string
	before                     []byte
}

func newPaneCLIFixture(t *testing.T, fixture brokerCLI) paneCLIFixture {
	t.Helper()
	database, conn := fixture.database(t, "pane")
	seedMemberCLI(t, conn)
	pane := paneCLIFixture{brokerCLI: fixture, database: database, bin: filepath.Join(fixture.root, "bin"),
		server: filepath.Join(fixture.root, "recorded tmux.sock"), log: filepath.Join(fixture.root, "tmux-argv")}
	execBrokerSQL(t, conn, "UPDATE member_placements SET mux_server="+sqlite3.Quote(pane.server))
	if err := os.Mkdir(pane.bin, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(pane.bin, "tmux"), []byte(paneCLIExecutable), 0o700); err != nil {
		t.Fatal(err)
	}
	var err error
	pane.before, err = os.ReadFile(pane.path("pane"))
	if err != nil {
		t.Fatal(err)
	}
	return pane
}

func (p paneCLIFixture) run(t *testing.T, mode string, args ...string) processObservation {
	t.Helper()
	if err := os.WriteFile(p.log, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	env := []string{"PATH=" + p.bin, "CAFLEET_TEST_PANE_ARGV=" + p.log, "CAFLEET_TEST_PANE_MODE=" + mode}
	args = append([]string{"--database-url", p.database, "member"}, args...)
	if p.reference == "" {
		for _, entry := range env {
			key, value, _ := strings.Cut(entry, "=")
			t.Setenv(key, value)
		}
		return p.brokerCLI.run(t, args...)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, p.reference, args...)
	cmd.Dir, cmd.Env = p.root, append(p.environment(), env...)
	var out, errOut bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, &errOut
	status := 0
	if err := cmd.Run(); err != nil {
		var exited *exec.ExitError
		if !errors.As(err, &exited) || exited.ExitCode() < 0 {
			t.Fatalf("Rust pane command: %v, stdout %q, stderr %q", err, out.String(), errOut.String())
		}
		status = exited.ExitCode()
	}
	return processObservation{Status: status, Stdout: out.String(), Stderr: errOut.String()}
}

func (p paneCLIFixture) check(t *testing.T, mode string, want processObservation, args ...string) {
	t.Helper()
	if got := p.run(t, mode, args...); got != want {
		t.Fatalf("%q\n got %s\nwant %s", args, got, want)
	}
}

func (p paneCLIFixture) targetCheck() []string {
	return []string{"-S", p.server, "display-message", "-p", "-t", "%2", "#{pane_id}|#{window_id}|#{session_name}"}
}

func (p paneCLIFixture) checkCalls(t *testing.T, want ...[]string) {
	t.Helper()
	data, err := os.ReadFile(p.log)
	if err != nil {
		t.Fatal(err)
	}
	var lines []string
	if len(data) != 0 {
		lines = strings.Split(strings.TrimSuffix(string(data), "\n"), "\n")
	}
	if len(lines) != len(want) {
		t.Fatalf("stub calls = %q, want %v", lines, want)
	}
	for i, line := range lines {
		if got := strings.Split(strings.TrimSuffix(line, "\x00"), "\x00"); !slices.Equal(got, want[i]) {
			t.Fatalf("stub call %d = %q, want %q", i, got, want[i])
		}
	}
}

func (p paneCLIFixture) checkReadOnly(t *testing.T) {
	t.Helper()
	data, err := os.ReadFile(p.path("pane"))
	if err != nil || !bytes.Equal(p.before, data) {
		t.Fatalf("pane command changed the database: %v", err)
	}
}
