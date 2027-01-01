//go:build darwin || linux

package host

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strconv"
	"testing"
	"time"
)

func TestProcessExecutableUsesLiveFileIdentity(t *testing.T) {
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	self, err = filepath.EvalSymlinks(self)
	if err != nil {
		t.Fatal(err)
	}
	if path, same, err := ProcessExecutable(os.Getpid()); path != self || !same || err != nil {
		t.Fatalf("current executable = %q, same=%v, err=%v; want %q with matching identity", path, same, err, self)
	}

	scratch, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	childExecutable := filepath.Join(scratch, "distinct host test")
	binary, err := os.ReadFile(self)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(childExecutable, binary, 0o700); err != nil {
		t.Fatal(err)
	}

	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := reexecHostTest(t, ctx, "TestHostProcessHelper")
	cmd.Path, cmd.Args[0], cmd.Dir = childExecutable, childExecutable, scratch
	cmd.Env = []string{"CAFLEET_TEST_HOST_PROCESS=1", "HOME=" + scratch, "TMPDIR=" + scratch, "LC_ALL=C"}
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
	var report processReport
	if err := json.NewDecoder(output).Decode(&report); err != nil {
		t.Fatalf("decode child executable observation: %v", err)
	}
	pid := cmd.Process.Pid
	if report.PID != pid || report.Parent != os.Getpid() || report.Executable != childExecutable {
		t.Fatalf("inconsistent private child observation: %+v, want PID %d and path %q", report, pid, childExecutable)
	}
	if path, same, err := ProcessExecutable(pid); path != childExecutable || same || err != nil {
		t.Fatalf("copied executable = %q, same=%v, err=%v; want %q with distinct identity", path, same, err, childExecutable)
	}

	if err := input.Close(); err != nil {
		t.Fatal(err)
	}
	if err := cmd.Wait(); err != nil {
		t.Fatalf("reap private child: %v", err)
	}
	if path, same, err := ProcessExecutable(pid); path != "" || same || err == nil {
		t.Fatalf("reaped child %d returned executable %q, same=%v, err=%v", pid, path, same, err)
	}
}

func TestProcessExecutableRejectsInvalidPID(t *testing.T) {
	pids := []int{0, -1}
	if strconv.IntSize == 64 {
		overflow := int64(1) << 31
		pids = append(pids, int(overflow))
	}
	for _, pid := range pids {
		t.Run(strconv.Itoa(pid), func(t *testing.T) {
			if path, same, err := ProcessExecutable(pid); path != "" || same || err == nil {
				t.Fatalf("invalid pid %d returned executable %q, same=%v, err=%v", pid, path, same, err)
			}
		})
	}
}
