package mux

import (
	"bytes"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestSystemRunnerBinaryExistsUsesAbsoluteExecutablePATHEntries(t *testing.T) {
	root := t.TempDir()
	t.Chdir(root)
	t.Setenv("GODEBUG", "")
	for _, dir := range []string{"relative", "directory", "noexec", "absolute"} {
		if err := os.Mkdir(filepath.Join(root, dir), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	const name = "cafleet-private-stub"
	if err := os.Mkdir(filepath.Join(root, "directory", name), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "noexec", name), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	for _, dir := range []string{"relative", "absolute"} {
		fixture := "#!/bin/sh\nprintf '" + dir + "\\n'\n"
		if err := os.WriteFile(filepath.Join(root, dir, name), []byte(fixture), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	absolute := filepath.Join(root, "absolute")
	nonmatches := []string{filepath.Join(root, "directory"), filepath.Join(root, "noexec")}
	runner := SystemRunner{}
	t.Run("relative match first", func(t *testing.T) {
		path := append(append([]string(nil), nonmatches...), "relative", absolute)
		t.Setenv("PATH", strings.Join(path, string(os.PathListSeparator)))
		if runner.BinaryExists(name) {
			t.Error("relative first match must be unavailable even when an absolute match follows")
		}
		out, err := runner.RunFor([]string{name}, time.Second)
		var failure *RunFailure
		if out != "" || !errors.As(err, &failure) || failure.Kind != RunNotStarted || !strings.Contains(failure.Detail, exec.ErrDot.Error()) {
			t.Fatalf("relative first match returned (%q, %v), want ErrDot before launch", out, err)
		}
	})
	t.Run("absolute match first", func(t *testing.T) {
		path := append(append([]string(nil), nonmatches...), absolute, "relative")
		t.Setenv("PATH", strings.Join(path, string(os.PathListSeparator)))
		if !runner.BinaryExists(name) {
			t.Fatal("absolute first match must be available")
		}
		if out, err := runner.RunFor([]string{name}, time.Second); err != nil || out != "absolute\n" {
			t.Fatalf("absolute first match returned (%q, %v), want absolute fixture output", out, err)
		}
	})
}

func TestSystemRunnerPreservesArgvAndReturnsLossyStdout(t *testing.T) {
	argv, pidFile := systemTestArgv(t, "capture", "literal space", "", `; $x | '*'`, "日本語")
	got, err := (SystemRunner{}).Run(argv)
	const want = "literal space\x00\x00; $x | '*'\x00日本語\x00���\n"
	if err != nil || got != want {
		t.Fatalf("Run = (%q, %v), want (%q, nil)", got, err, want)
	}
	assertSystemChildReaped(t, pidFile)
}

func TestSystemRunnerDistinguishesSpawnFromStartedFailures(t *testing.T) {
	dir := t.TempDir()
	denied := filepath.Join(dir, "permission-denied")
	if err := os.WriteFile(denied, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, path string
		kind       RunFailureKind
		detail     string
	}{
		{"missing executable", filepath.Join(dir, "missing"), RunBinaryNotFound, "No such file or directory (os error 2)"},
		{"nonexecutable file", denied, RunNotStarted, "Permission denied (os error 13)"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := (SystemRunner{}).RunFor([]string{tc.path}, time.Second)
			assertSystemFailure(t, got, err, tc.kind, tc.detail)
		})
	}
	t.Run("started child returns stderr only", func(t *testing.T) {
		argv, pidFile := systemTestArgv(t, "failed")
		got, err := (SystemRunner{}).Run(argv)
		assertSystemFailure(t, got, err, RunFailed, "  private error �\n")
		assertSystemChildReaped(t, pidFile)
	})
}

func TestSystemRunnerDoesNotSpawnAtZeroBudget(t *testing.T) {
	argv, pidFile := systemTestArgv(t, "capture")
	got, err := (SystemRunner{}).RunFor(argv, 0)
	assertSystemFailure(t, got, err, RunNotStarted, "command deadline expired before launch")
	if _, err := os.Stat(pidFile); !os.IsNotExist(err) {
		t.Fatalf("zero-budget child PID file: %v", err)
	}
}

func TestSystemRunnerDrainsConcurrentStreamsUntilExit(t *testing.T) {
	argv, pidFile := systemTestArgv(t, "bulk")
	got, err := (SystemRunner{}).RunFor(argv, 5*time.Second)
	assertSystemFailure(t, got, err, RunFailed, strings.Repeat("e", 1024*1024))
	assertSystemChildReaped(t, pidFile)
}

func TestSystemRunnerBoundsPipeAndExitWaits(t *testing.T) {
	for _, mode := range []string{"closed-pipes", "inherited-pipes", "flood"} {
		t.Run(mode, func(t *testing.T) {
			argv, pidFile := systemTestArgv(t, mode)
			start := time.Now()
			got, err := (SystemRunner{}).RunFor(argv, 220*time.Millisecond)
			elapsed := time.Since(start)
			assertSystemFailure(t, got, err, RunTimeout, "")
			if elapsed < 180*time.Millisecond || elapsed > time.Second {
				t.Fatalf("RunFor(%s) returned after %s, want the 220 ms deadline", mode, elapsed)
			}
			assertSystemChildReaped(t, pidFile)
		})
	}
}

func assertSystemFailure(t *testing.T, out string, err error, kind RunFailureKind, detail string) {
	t.Helper()
	var failure *RunFailure
	if !errors.As(err, &failure) {
		t.Fatalf("Run returned %d output bytes and %v, want failure kind %v", len(out), err, kind)
	}
	if failure.Kind != kind || failure.Detail != detail || out != "" {
		t.Fatalf("Run returned %d output bytes, kind %v, detail %.120q (%d bytes); want empty output, kind %v, detail %.120q (%d bytes)",
			len(out), failure.Kind, failure.Detail, len(failure.Detail), kind, detail, len(detail))
	}
}

func systemTestArgv(t *testing.T, mode string, args ...string) ([]string, string) {
	t.Helper()
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	pidFile := filepath.Join(dir, "pid")
	t.Setenv("PATH", dir)
	t.Setenv("CAFLEET_MUX_SYSTEM_TEST_MODE", mode)
	t.Setenv("CAFLEET_MUX_SYSTEM_TEST_PID_FILE", pidFile)
	return append([]string{executable, "-test.run=^TestSystemRunnerPrivateChild$", "--"}, args...), pidFile
}

func assertSystemChildReaped(t *testing.T, pidFile string) {
	t.Helper()
	pidText, err := os.ReadFile(pidFile)
	if err != nil {
		t.Fatal(err)
	}
	pid, err := strconv.Atoi(string(pidText))
	if err != nil || pid <= 0 {
		t.Fatalf("invalid stub PID %q: %v", pidText, err)
	}
	var status syscall.WaitStatus
	if _, err := syscall.Wait4(pid, &status, syscall.WNOHANG, nil); !errors.Is(err, syscall.ECHILD) {
		t.Fatalf("runner did not reap direct child %d: wait status %v, error %v", pid, status, err)
	}
}

func TestSystemRunnerPrivateChild(t *testing.T) {
	mode := os.Getenv("CAFLEET_MUX_SYSTEM_TEST_MODE")
	if mode == "" {
		return
	}
	if mode == "hold-pipes" {
		time.Sleep(2 * time.Second)
		os.Exit(0)
	}
	if err := os.WriteFile(os.Getenv("CAFLEET_MUX_SYSTEM_TEST_PID_FILE"), []byte(strconv.Itoa(os.Getpid())), 0o600); err != nil {
		t.Fatal(err)
	}
	switch mode {
	case "capture":
		fmt.Fprint(os.Stdout, strings.Join(flag.Args(), "\x00"), "\x00\xff\xfe\xe2\x82\n")
		fmt.Fprint(os.Stderr, "unselected diagnostic")
		os.Exit(0)
	case "failed":
		fmt.Fprint(os.Stdout, "unselected output")
		fmt.Fprint(os.Stderr, "  private error \xff\n")
		os.Exit(9)
	case "bulk":
		done := make(chan error, 1)
		go func() {
			_, err := os.Stdout.Write(bytes.Repeat([]byte{'o'}, 1024*1024))
			done <- err
		}()
		_, err := os.Stderr.Write(bytes.Repeat([]byte{'e'}, 1024*1024))
		if err := errors.Join(err, <-done); err != nil {
			t.Fatal(err)
		}
		os.Exit(9)
	case "closed-pipes":
		_ = os.Stdout.Close()
		_ = os.Stderr.Close()
		time.Sleep(2 * time.Second)
		os.Exit(0)
	case "inherited-pipes":
		peer := exec.Command(os.Args[0], "-test.run=^TestSystemRunnerPrivateChild$")
		peer.Env = append(os.Environ(), "CAFLEET_MUX_SYSTEM_TEST_MODE=hold-pipes")
		peer.Stdout, peer.Stderr = os.Stdout, os.Stderr
		if err := peer.Start(); err != nil {
			t.Fatal(err)
		}
		if err := peer.Process.Release(); err != nil {
			t.Fatal(err)
		}
		os.Exit(0)
	case "flood":
		payload := bytes.Repeat([]byte{'x'}, 1024)
		end := time.Now().Add(2 * time.Second)
		for time.Now().Before(end) {
			if _, err := os.Stdout.Write(payload); err != nil {
				os.Exit(9)
			}
			if _, err := os.Stderr.Write(payload); err != nil {
				os.Exit(9)
			}
			time.Sleep(100 * time.Microsecond)
		}
		os.Exit(0)
	default:
		t.Fatalf("unknown stub mode %q", mode)
	}
}
