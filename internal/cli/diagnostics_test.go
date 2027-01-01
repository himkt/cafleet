package cli

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

type processObservation struct {
	Stdout string
	Stderr string
	Status int
}

func (o processObservation) String() string {
	return fmt.Sprintf("status %d, stdout %q, stderr %q", o.Status, o.Stdout, o.Stderr)
}

type cliFixture struct {
	root string
}

func (f cliFixture) path(name string) string {
	return filepath.Join(f.root, name+".db")
}

func (f cliFixture) url(name string) string { return "sqlite:///" + f.path(name) }

func checkCLI(t *testing.T, want processObservation, args ...string) {
	t.Helper()
	if got := observeCLI(args...); got != want {
		t.Fatalf("%q\n got %s\nwant %s", args, got, want)
	}
}

func observeCLI(args ...string) processObservation {
	var stdout, stderr bytes.Buffer
	status := Run(args, &stdout, &stderr)
	return processObservation{Status: status, Stdout: stdout.String(), Stderr: stderr.String()}
}

func TestCLIParseDiagnostics(t *testing.T) {
	for _, tc := range []struct {
		name  string
		args  []string
		first []string
	}{
		{"message send missing sender", []string{"message", "send", "--to-member-id", "2", "hello"}, []string{"--from-member-id", "<FROM_MEMBER_ID>"}},
		{"member create missing body", []string{"member", "create", "--fleet-id", "1", "--name", "worker"}, []string{"PROMPT", "--file"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got := observeCLI(tc.args...)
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
		got := observeCLI("--database-url")
		first, _, _ := strings.Cut(got.Stderr, "\n")
		if got.Status != 2 || got.Stdout != "" || first != "error: invalid value '' for '--database-url <URL>'" {
			t.Fatalf("missing selector value: %s", got)
		}
	})
	t.Run("exec usage identifies the Director", func(t *testing.T) {
		got := observeCLI("member", "exec", "2")
		_, suffix, found := strings.Cut(got.Stderr, "\nUsage: ")
		usage, _, _ := strings.Cut(suffix, "\n")
		if got.Status != 2 || got.Stdout != "" || !found || !strings.Contains(usage, "--from-member-id <DIRECTOR_MEMBER_ID>") {
			t.Fatalf("exec usage: %s", got)
		}
	})
}

func TestCLIHelpRegistry(t *testing.T) {
	fleet := observeCLI("fleet", "--help")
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
	member := observeCLI("member", "create", "--help")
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
}

func TestCLISetupRejectsInvalidHomeBeforeExplicitDatabase(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
	for _, home := range []string{"", "relative"} {
		t.Run("HOME="+home, func(t *testing.T) {
			parent := filepath.Join(fixture.root, "databases", "new")
			args := []string{"setup", "--database-url", "sqlite:///" + filepath.Join(parent, "registry.db")}
			t.Setenv("HOME", home)
			got := observeCLI(args...)
			if got.Status != 1 || got.Stdout != "" || !strings.Contains(got.Stderr, "HOME must be an absolute path") {
				t.Errorf("setup invalid HOME: %s", got)
			}
			if _, err := os.Lstat(parent); !os.IsNotExist(err) {
				t.Fatalf("setup touched explicit database parent: %v", err)
			}
		})
	}
}
