//go:build darwin || linux

package host

import (
	"context"
	"encoding/json"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

func TestProcessIdentityThroughReaping(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := reexecHostTest(t, ctx, "TestHostProcessHelper", "CAFLEET_TEST_HOST_PROCESS=1")
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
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
		cancel()
		if cmd.ProcessState == nil {
			_ = cmd.Wait()
		}
	})
	var child processReport
	if err := json.NewDecoder(output).Decode(&child); err != nil {
		t.Fatalf("decode child process observations: %v", err)
	}
	pid := cmd.Process.Pid
	info, err := InspectProcess(pid)
	if err != nil || info == nil {
		t.Fatalf("inspect live child %d: %+v, %v", pid, info, err)
	}
	if child.PID != pid || child.Parent != os.Getpid() || child.Group != pid {
		t.Fatalf("inconsistent child process observations: %+v", child)
	}
	got := processReport{info.Identity.PID, info.ParentPID, info.ProcessGroupID,
		info.RealUID, info.EffectiveUID, info.RealGID, info.EffectiveGID, info.Executable}
	if got != child {
		t.Errorf("live process = %+v, want %+v", got, child)
	}
	if info.Zombie || info.Identity.StartIdentity == "" {
		t.Fatalf("invalid live process identity: %+v", info)
	}
	assertProcessMatches(t, info.Identity, true)
	stale := info.Identity
	stale.StartIdentity += ":different-generation"
	assertProcessMatches(t, stale, false)

	if err := input.Close(); err != nil {
		t.Fatal(err)
	}
	for {
		zombie, err := InspectProcess(pid)
		if err == nil && zombie != nil && zombie.Zombie {
			if zombie.Identity != info.Identity {
				t.Fatalf("unreaped identity = %+v, want %+v", zombie.Identity, info.Identity)
			}
			break
		}
		select {
		case <-ctx.Done():
			t.Fatalf("no zombie observation before the deadline: %+v, %v", zombie, err)
		case <-time.After(time.Millisecond):
		}
	}
	assertProcessMatches(t, info.Identity, true)
	if err := cmd.Wait(); err != nil {
		t.Fatalf("reap child: %v", err)
	}
	if after, err := InspectProcess(pid); err != nil || after != nil {
		t.Fatalf("inspect reaped child %d: %+v, %v", pid, after, err)
	}
	assertProcessMatches(t, info.Identity, false)
}

func TestProcessInspectionRejectsUnrepresentablePID(t *testing.T) {
	pid := int(1) << 31
	if info, err := InspectProcess(pid); info != nil || err == nil {
		t.Fatalf("inspect out-of-range pid %d: %+v, %v", pid, info, err)
	}
	identity := ProcessIdentity{PID: pid, StartIdentity: "unknown"}
	if matches, err := identity.Matches(); matches || err == nil {
		t.Fatalf("match out-of-range pid %d: %v, %v", pid, matches, err)
	}
}

type processReport struct {
	PID, Parent, Group    int
	RealUID, EffectiveUID int
	RealGID, EffectiveGID int
	Executable            string
}

func TestHostProcessHelper(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_HOST_PROCESS") != "1" {
		return
	}
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	executable, err = filepath.EvalSymlinks(executable)
	if err != nil {
		t.Fatal(err)
	}
	group, err := syscall.Getpgid(0)
	if err != nil {
		t.Fatal(err)
	}
	report := processReport{os.Getpid(), os.Getppid(), group,
		os.Getuid(), os.Geteuid(), os.Getgid(), os.Getegid(), executable}
	if err := json.NewEncoder(os.Stdout).Encode(report); err != nil {
		t.Fatal(err)
	}
	if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
		t.Fatal(err)
	}
	os.Exit(0)
}

func reexecHostTest(t *testing.T, ctx context.Context, test string, environment ...string) *exec.Cmd {
	t.Helper()
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.CommandContext(ctx, executable, "-test.run=^"+test+"$")
	cmd.Env = append(os.Environ(), environment...)
	return cmd
}

func assertProcessMatches(t *testing.T, identity ProcessIdentity, want bool) {
	t.Helper()
	if got, err := identity.Matches(); err != nil || got != want {
		t.Fatalf("match %+v: %v, %v; want %v", identity, got, err, want)
	}
}
