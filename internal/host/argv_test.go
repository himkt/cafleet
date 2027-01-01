//go:build darwin || linux

package host

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"
)

func TestProcessArgvReadsPrivateChildAndDetectsReaping(t *testing.T) {
	cmd, input := argvTestStart(t, "launch", "--database-url", "sqlite:////tmp/private fleet.db", "", "日本語", "line\nbreak", "")
	pid := cmd.Process.Pid
	if got, err := ProcessArgv(pid); err != nil || !slices.Equal(got, cmd.Args) {
		t.Fatalf("live argv = %q, %v; want %q", got, err, cmd.Args)
	}
	if err := input.Close(); err != nil {
		t.Fatal(err)
	}
	if err := cmd.Wait(); err != nil {
		t.Fatalf("reap argv fixture: %v", err)
	}
	if got, err := ProcessArgv(pid); err != nil || got != nil {
		t.Fatalf("reaped argv = %q, %v; want a proved absence", got, err)
	}
}

func TestProcessArgvHandlesInvalidUTF8(t *testing.T) {
	cmd, _ := argvTestStart(t, "bad\xff\xff\xc3(end", "after")
	got, err := ProcessArgv(cmd.Process.Pid)
	switch runtime.GOOS {
	case "darwin":
		if err == nil || got != nil {
			t.Fatalf("invalid Darwin argv = %q, %v; want a decoding error", got, err)
		}
	case "linux":
		want := slices.Clone(cmd.Args)
		want[len(want)-2] = "bad���(end"
		if err != nil || !slices.Equal(got, want) {
			t.Fatalf("invalid Linux argv = %q, %v; want %q", got, err, want)
		}
	}
}

func TestProcessArgvRejectsInvalidPID(t *testing.T) {
	for _, pid := range []int{-1, 0} {
		if got, err := ProcessArgv(pid); err == nil || got != nil {
			t.Errorf("argv for invalid PID %d = %q, %v; want an input error", pid, got, err)
		}
	}
}

func TestNestedPIDNamespaceNative(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := reexecHostTest(t, ctx, "TestHostArgvNamespaceHelper", "CAFLEET_TEST_HOST_NAMESPACE_MODE=current")
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("observe native PID namespace: %v\n%s", err, out)
	}
}

func TestHostArgvNamespaceHelper(t *testing.T) {
	mode := os.Getenv("CAFLEET_TEST_HOST_NAMESPACE_MODE")
	if mode == "" {
		return
	}
	var want bool
	switch mode {
	case "current":
		if runtime.GOOS == "linux" {
			status, err := os.ReadFile("/proc/self/status")
			if err != nil {
				t.Fatal(err)
			}
			for _, line := range strings.Split(string(status), "\n") {
				if name, values, found := strings.Cut(line, ":"); found && name == "NSpid" {
					want = len(strings.Fields(values)) > 1
					break
				}
			}
		}
	case "new-pid-namespace":
		if os.Getpid() != 1 {
			t.Fatalf("private namespace child has PID %d, want 1", os.Getpid())
		}
		want = true
	default:
		t.Fatalf("unknown PID namespace fixture mode %q", mode)
	}
	if got, err := NestedPIDNamespace(); err != nil || got != want {
		t.Fatalf("nested PID namespace = %t, %v; want %t", got, err, want)
	}
	fmt.Println(want)
	os.Exit(0)
}

func TestHostArgvHelper(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_HOST_ARGV") != "1" {
		return
	}
	if _, err := os.Stdout.WriteString("ready\n"); err != nil {
		t.Fatal(err)
	}
	if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
		t.Fatal(err)
	}
	os.Exit(0)
}

func argvTestStart(t *testing.T, args ...string) (*exec.Cmd, io.WriteCloser) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	cmd := reexecHostTest(t, ctx, "TestHostArgvHelper", "CAFLEET_TEST_HOST_ARGV=1", "CAFLEET_TEST_ARGV_ENV_ONLY=this is not an argument")
	cmd.Args[0] = "private argv fixture"
	cmd.Args = append(cmd.Args, "--")
	cmd.Args = append(cmd.Args, args...)
	input, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	output, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = input.Close()
		if cmd.ProcessState == nil {
			if err := cmd.Wait(); err != nil {
				t.Error(err)
			}
		}
	})
	var ready [len("ready\n")]byte
	if _, err := io.ReadFull(output, ready[:]); err != nil || string(ready[:]) != "ready\n" {
		t.Fatalf("argv fixture did not start: %q, %v", ready, err)
	}
	return cmd, input
}
