package cli

import (
	"bytes"
	"context"
	"crypto/sha256"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const lookupCLIPrompt = "[cafleet #21 from #14] resume your work if something was running | fetch"

func TestLookupCLIParsesHiddenHookWithoutLoadingSettings(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		const hint = "\n\nFor more information, try '--help'.\n"
		const usage = "cafleet internal-lookup <BACKEND>"
		const optionUsage = "cafleet internal-lookup [OPTIONS] <BACKEND>"
		const help = `Usage: cafleet internal-lookup [OPTIONS] <BACKEND>

Arguments:
` + "  <BACKEND>  \n" + `
Options:
      --database-url <URL>  SQLite database URL ` + "`sqlite:///<path>`" + ` [default: the running version's database under ~/.local/share/cafleet]
  -h, --help                Print help
`
		for _, tc := range []struct {
			name string
			args []string
			want processObservation
		}{
			{"missing backend", []string{"internal-lookup"}, processObservation{Status: 2, Stderr: "error: the following required arguments were not provided: <BACKEND>\n\nUsage: " + usage + hint}},
			{"extra backend argument", []string{"internal-lookup", "codex", "extra"}, processObservation{Status: 2, Stderr: "error: unexpected argument 'extra' found\n\nUsage: " + optionUsage + hint}},
			{"unknown flag", []string{"internal-lookup", "codex", "--unexpected"}, processObservation{Status: 2, Stderr: "error: unexpected argument '--unexpected' found\n\n  tip: to pass '--unexpected' as a value, use '-- --unexpected'\n\nUsage: " + usage + hint}},
			{"duplicate leaf database option", []string{"internal-lookup", "codex", "--database-url", "bad", "--database-url", "other"}, processObservation{Status: 2, Stderr: "error: the argument '--database-url <URL>' cannot be used multiple times\n\nUsage: " + optionUsage + hint}},
			{"explicit help", []string{"internal-lookup", "--help"}, processObservation{Stdout: help}},
			{"unsupported literal backend", []string{"internal-lookup", "--", "--unsupported"}, processObservation{Stdout: "{}\n"}},
			{"lookup ignores invalid database selection", []string{"--database-url", "bad", "internal-lookup", "codex", "--database-url", "also invalid"}, processObservation{Stdout: "{}\n"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				got := runLookupCLI(t, fixture, "", lookupCLIRequest("codex"), tc.args...)
				if got != tc.want {
					t.Fatalf("got %s\nwant %s", got, tc.want)
				}
			})
		}
		rootHelp := runLookupCLI(t, fixture, "", "", "--help")
		if rootHelp.Status != 0 || rootHelp.Stderr != "" || strings.Contains(rootHelp.Stdout, "internal-lookup") {
			t.Fatalf("hidden hook exposed in root help or help failed: %s", rootHelp)
		}
	})
}

func TestLookupCLIInvalidHookRequestsReturnEmptyWithoutOpeningPeer(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		lookupDir, peer := openLookupCLIPeer(t, "codex")
		valid := lookupCLIRequest("codex")
		for _, tc := range []struct{ name, body string }{
			{"incomplete JSON", strings.TrimSuffix(valid, "}")},
			{"Claude turn field passed to Codex", strings.Replace(valid, `"turn_id"`, `"prompt_id"`, 1)},
			{"wrong hook event", strings.Replace(valid, "UserPromptSubmit", "OtherEvent", 1)},
			{"missing session ID", strings.Replace(valid, `"session_id":"fixture-session",`, "", 1)},
			{"empty turn ID", strings.Replace(valid, `"fixture-turn"`, `""`, 1)},
		} {
			t.Run(tc.name, func(t *testing.T) {
				if got := runLookupCLI(t, fixture, lookupDir, tc.body, "internal-lookup", "codex"); got != (processObservation{Stdout: "{}\n"}) {
					t.Fatal(got)
				}
			})
		}
		if err := peer.SetDeadline(time.Now().Add(25 * time.Millisecond)); err != nil {
			t.Fatal(err)
		}
		stream, err := peer.AcceptUnix()
		if stream != nil {
			stream.Close()
			t.Fatal("invalid hook input connected to the private peer")
		}
		if !errors.Is(err, os.ErrDeadlineExceeded) {
			t.Fatalf("private peer accept = %v, want deadline", err)
		}
	})
}

func TestLookupCLIProjectsAuthorizedHookResponses(t *testing.T) {
	const data = `CAFleet message lookup` + "\n" + `{"text":"from sender: 雪 \u003ctag\u003e"}`
	for _, tc := range []struct{ backend, name, response, stdout string }{
		{"claude", "Claude attachment", fmt.Sprintf("%q", data), fmt.Sprintf("{\"hookSpecificOutput\":{\"hookEventName\":\"UserPromptSubmit\",\"additionalContext\":%q}}\n", data)},
		{"codex", "Codex attachment", fmt.Sprintf("%q", data), fmt.Sprintf("{\"hookSpecificOutput\":{\"hookEventName\":\"UserPromptSubmit\",\"additionalContext\":%q}}\n", data)},
		{"opencode", "OpenCode context", fmt.Sprintf("%q", data), fmt.Sprintf("{\"context\":%q}\n", data)},
		{"codex", "wrong response type", `{"context":"untyped attachment"}`, "{}\n"},
		{"claude", "incomplete response", `"unterminated`, "{}\n"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := brokerCLI{paritySandbox: newParitySandbox(t)}
			dir, listener := openLookupCLIPeer(t, tc.backend)
			peer := serveLookupCLIPeer(t, listener, tc.response)
			got := runLookupCLI(t, fixture, dir, lookupCLIRequest(tc.backend), "internal-lookup", tc.backend)
			if got != (processObservation{Stdout: tc.stdout}) {
				t.Errorf("authorized hook got %s, want stdout %q", got, tc.stdout)
			}
			if err := listener.SetDeadline(time.Now()); err != nil {
				t.Fatal(err)
			}
			if err := <-peer; err != nil {
				t.Fatal(err)
			}
		})
	}
}

func lookupCLIRequest(backend string) string {
	if backend == "opencode" {
		return fmt.Sprintf(`{"session_id":"fixture-session","turn_id":"fixture-turn","prompt":%q}`, lookupCLIPrompt)
	}
	turn := "turn_id"
	if backend == "claude" {
		turn = "prompt_id"
	}
	return fmt.Sprintf(`{"session_id":"fixture-session",%q:"fixture-turn","hook_event_name":"UserPromptSubmit","prompt":%q}`, turn, lookupCLIPrompt)
}

func openLookupCLIPeer(t *testing.T, backend string) (string, *net.UnixListener) {
	t.Helper()
	// The 64-byte socket name needs room within Darwin's Unix path limit.
	dir, err := os.MkdirTemp("/tmp", "cfl-cli-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	name := fmt.Sprintf("%x", sha256.Sum256([]byte(backend+":"+lookupCLIPrompt)))
	path := filepath.Join(dir, name)
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	return dir, listener
}

func serveLookupCLIPeer(t *testing.T, listener *net.UnixListener, response string) <-chan error {
	t.Helper()
	if err := listener.SetDeadline(time.Now().Add(3 * time.Second)); err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		stream, err := listener.AcceptUnix()
		if err != nil {
			done <- err
			return
		}
		if err := stream.SetWriteDeadline(time.Now().Add(time.Second)); err != nil {
			done <- errors.Join(err, stream.Close())
			return
		}
		_, err = io.WriteString(stream, response)
		done <- errors.Join(err, stream.Close())
	}()
	return done
}

func runLookupCLI(t *testing.T, fixture brokerCLI, dir, request string, args ...string) processObservation {
	t.Helper()
	executable := fixture.reference
	environment := append(fixture.environment(), "HOME=unusable-relative-home")
	if executable == "" {
		var err error
		executable, err = os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		args = append([]string{"-test.run=^TestLookupCLIPrivateChild$", "--"}, args...)
		environment = append(environment, "CAFLEET_TEST_LOOKUP_CLI_CHILD=1")
	}
	if dir != "" {
		environment = append(environment, "CAFLEET_LOOKUP_DIR="+dir, "CAFLEET_LOOKUP_EXE="+executable)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, executable, args...)
	cmd.Dir, cmd.Env, cmd.Stdin = fixture.root, environment, strings.NewReader(request)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	status := 0
	if err := cmd.Run(); err != nil {
		var exited *exec.ExitError
		if !errors.As(err, &exited) || exited.ExitCode() < 0 {
			t.Fatalf("lookup subprocess: %v, stdout %q, stderr %q", err, stdout.String(), stderr.String())
		}
		status = exited.ExitCode()
	}
	return processObservation{Status: status, Stdout: stdout.String(), Stderr: stderr.String()}
}

func TestLookupCLIPrivateChild(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_LOOKUP_CLI_CHILD") == "1" {
		os.Exit(Run(flag.Args(), os.Stdout, os.Stderr))
	}
}
