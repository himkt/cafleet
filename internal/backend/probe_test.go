package backend

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestEnsureAvailableChecksConfigurationThenBinaryThenSelectedPreset(t *testing.T) {
	home, bin, relocated := t.TempDir(), t.TempDir(), t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("PATH", bin)
	t.Setenv("OPENCODE_CONFIG_DIR", "relative-preset-location")
	got, err := EnsureAvailable("opencode", "cafleet-ask")
	assertBackendProbeFailure(t, got, err, "OPENCODE_CONFIG_DIR must be an absolute path (got 'relative-preset-location')")
	t.Setenv("OPENCODE_CONFIG_DIR", relocated)
	got, err = EnsureAvailable("opencode", "cafleet-ask")
	assertBackendProbeFailure(t, got, err, "binary opencode not found on PATH")

	program := backendProbeStub(t, filepath.Join(t.TempDir(), "custom opencode"), `
[ "$#" -eq 1 ] && [ "$1" = --version ] || exit 8
printf 'opencode v2.4.5-beta.4+operator.12\r\n1.0.0 2.0.0\n'
`)
	selected := filepath.Join(bin, "opencode")
	if err := os.Symlink(program, selected); err != nil {
		t.Fatal(err)
	}
	agents := filepath.Join(relocated, "agents")
	if err := os.Mkdir(agents, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(agents, "cafleet.md"), []byte("operator-edited preset"), 0o600); err != nil {
		t.Fatal(err)
	}
	got, err = EnsureAvailable("opencode", "cafleet-ask")
	want := fmt.Sprintf("cannot read opencode agent preset at %s: No such file or directory (os error 2); run 'cafleet setup --coding-agent opencode' first", filepath.Join(agents, "cafleet-ask.md"))
	assertBackendProbeFailure(t, got, err, want)

	resolved, err := EnsureAvailable("opencode", "cafleet")
	if err != nil || resolved != selected {
		t.Fatalf("selected executable = (%q, %v), want %q", resolved, err, selected)
	}
	t.Setenv("PATH", t.TempDir())
	if got, err := ProbeNativeVersion("opencode", resolved, time.Now().Add(3*time.Second)); err != nil || got != "2.4.5-beta.4+operator.12" {
		t.Fatalf("version from selected executable = (%q, %v)", got, err)
	}
}

func TestProbeNativeVersionKeepsBoundedOutputAndRustLossyStderr(t *testing.T) {
	bin := t.TempDir()
	t.Setenv("PATH", bin)
	for _, tc := range []struct{ name, body, version, diagnostic string }{
		{
			"valid version before output cap", `printf 'v1.2.3\n'; printf '%131072s' ''; printf '\377'; printf '%131072s' '' >&2`,
			"1.2.3", "",
		},
		{
			"malformed stderr and failed exit", `printf '1.2.3\n'; printf 'why \377\376\342\202\r\nignored cause\n' >&2; exit 7`,
			"", "codex --version exited with exit status: 7: why ���",
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			program := backendProbeStub(t, filepath.Join(bin, "probe"), tc.body)
			got, err := ProbeNativeVersion("codex", program, time.Now().Add(3*time.Second))
			if tc.diagnostic != "" {
				assertBackendProbeFailure(t, got, err, tc.diagnostic)
			} else if err != nil || got != tc.version {
				t.Fatalf("probe = (%q, %v), want version %q", got, err, tc.version)
			}
		})
	}
}

func TestProbeNativeVersionHonorsCallerDeadlineAndReapsDirectChild(t *testing.T) {
	bin := t.TempDir()
	t.Setenv("PATH", bin)
	pidFile := filepath.Join(bin, "pid")
	t.Setenv("CAFLEET_TEST_BACKEND_PROBE_PID", pidFile)
	program := backendProbeStub(t, filepath.Join(bin, "claude"), `printf '%s' "$$" > "$CAFLEET_TEST_BACKEND_PROBE_PID"; exec /bin/sleep 3`)
	const budget = 700 * time.Millisecond
	started := time.Now()
	got, err := ProbeNativeVersion("claude", program, started.Add(budget))
	elapsed := time.Since(started)
	assertBackendProbeFailure(t, got, err, "claude --version did not finish within its deadline")
	if elapsed < budget-50*time.Millisecond || elapsed > 1700*time.Millisecond {
		t.Fatalf("probe returned after %s, want the supplied %s budget", elapsed, budget)
	}
	pidBytes, err := os.ReadFile(pidFile)
	if err != nil {
		t.Fatal(err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(pidBytes)))
	if err != nil || pid <= 0 {
		t.Fatalf("invalid child PID %q: %v", pidBytes, err)
	}
	var status syscall.WaitStatus
	if _, err := syscall.Wait4(pid, &status, syscall.WNOHANG, nil); !errors.Is(err, syscall.ECHILD) {
		t.Fatalf("version probe child was not reaped: PID %d, wait status %v, error %v", pid, status, err)
	}
}

func backendProbeStub(t *testing.T, path, body string) string {
	t.Helper()
	if err := os.WriteFile(path, []byte("#!/bin/sh\n"+body+"\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	return path
}

func assertBackendProbeFailure(t *testing.T, got string, err error, want string) {
	t.Helper()
	if got != "" || err == nil || err.Error() != want {
		t.Fatalf("probe = (%q, %v), want empty value and %q", got, err, want)
	}
}
