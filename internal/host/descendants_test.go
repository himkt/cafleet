//go:build darwin || linux

package host

import (
	"bufio"
	"context"
	"errors"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"slices"
	"syscall"
	"testing"
	"time"
)

func TestRecoverDescendantsEscalatesOnlyInVerifiedPrivateGroup(t *testing.T) {
	leader := descendantsTestStart(t, 0, "ordinary")
	survivor := descendantsTestStart(t, leader.identity.PID, "keep-after-term")
	other := descendantsTestStart(t, 0, "ordinary")
	descendantsTestMembers(t, leader.identity.PID, leader.identity, survivor.identity)
	descendantsTestMembers(t, other.identity.PID, other.identity)

	termDeadline := time.Now().Add(200 * time.Millisecond)
	cleanupDeadline := termDeadline.Add(4 * time.Second)
	outcome, err := RecoverDescendants(&leader.identity, termDeadline, cleanupDeadline)
	descendantsTestOutcome(t, outcome, err, true, "")
	if time.Now().Before(termDeadline) {
		t.Fatal("recovery completed before the TERM grace deadline with a TERM-resistant child")
	}
	if got, err := survivor.stdout.ReadString('\n'); err != nil || got != "term\n" {
		t.Fatalf("survivor received no TERM before escalation: %q, %v", got, err)
	}
	descendantsTestSignalExit(t, leader, syscall.SIGTERM)
	descendantsTestSignalExit(t, survivor, syscall.SIGKILL)
	if info, err := InspectProcess(other.identity.PID); err != nil || info == nil || info.Zombie || info.Identity != other.identity {
		t.Fatalf("recovery changed the unrelated private child: %+v, %v", info, err)
	}
	other.closeInput(t)
	if err := other.cmd.Wait(); err != nil {
		t.Fatalf("reap unrelated private child: %v", err)
	}
}

func TestRecoverDescendantsRefusesStaleLeaderGeneration(t *testing.T) {
	leader := descendantsTestStart(t, 0, "ordinary")
	member := descendantsTestStart(t, leader.identity.PID, "ordinary")
	descendantsTestMembers(t, leader.identity.PID, leader.identity, member.identity)
	stale := leader.identity
	stale.StartIdentity += ":different-generation"
	termDeadline := time.Now().Add(100 * time.Millisecond)
	outcome, err := RecoverDescendants(&stale, termDeadline, termDeadline.Add(time.Second))
	descendantsTestOutcome(t, outcome, err, false, "descendant ownership cannot be anchored to the recorded child generation")
	descendantsTestMembers(t, leader.identity.PID, leader.identity, member.identity)
	for _, child := range []*descendantsTestChild{member, leader} {
		child.closeInput(t)
		if err := child.cmd.Wait(); err != nil {
			t.Fatalf("stale recovery affected child %d: %v", child.identity.PID, err)
		}
	}
}

func TestRecoverDescendantsDistinguishesZombieLeaderFromLiveGroupMember(t *testing.T) {
	leader := descendantsTestStart(t, 0, "ordinary")
	member := descendantsTestStart(t, leader.identity.PID, "ordinary")
	leader.closeInput(t)
	descendantsTestWaitZombie(t, leader.identity)
	descendantsTestMembers(t, leader.identity.PID, member.identity)
	termDeadline := time.Now().Add(100 * time.Millisecond)
	outcome, err := RecoverDescendants(&leader.identity, termDeadline, termDeadline.Add(time.Second))
	descendantsTestOutcome(t, outcome, err, false, "descendant ownership cannot be anchored to the recorded child generation")
	descendantsTestMembers(t, leader.identity.PID, member.identity)

	member.closeInput(t)
	descendantsTestWaitZombie(t, member.identity)
	descendantsTestMembers(t, leader.identity.PID)
	termDeadline = time.Now().Add(100 * time.Millisecond)
	outcome, err = RecoverDescendants(&leader.identity, termDeadline, termDeadline.Add(time.Second))
	descendantsTestOutcome(t, outcome, err, true, "")
	for _, child := range []*descendantsTestChild{member, leader} {
		if err := child.cmd.Wait(); err != nil {
			t.Fatalf("reap zombie fixture %d: %v", child.identity.PID, err)
		}
	}
}

func TestRecoverDescendantsWithoutRecordedChildCompletes(t *testing.T) {
	now := time.Now()
	outcome, err := RecoverDescendants(nil, now, now)
	descendantsTestOutcome(t, outcome, err, true, "")
}

func TestLiveProcessGroupMembersRequiresPositiveGroup(t *testing.T) {
	for _, pid := range []int{-1, 0} {
		if got, err := LiveProcessGroupMembers(pid); err == nil || len(got) != 0 {
			t.Errorf("invalid group %d returned %v, %v; want validation error", pid, got, err)
		}
	}
}

type descendantsTestChild struct {
	cmd      *exec.Cmd
	stdin    io.WriteCloser
	stdout   *bufio.Reader
	identity ProcessIdentity
}

func descendantsTestStart(t *testing.T, group int, mode string) *descendantsTestChild {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	t.Cleanup(cancel)
	cmd := reexecHostTest(t, ctx, "TestHostDescendantsHelper", "CAFLEET_TEST_HOST_DESCENDANTS="+mode)
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true, Pgid: group}
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if cmd.ProcessState == nil {
			if err := cmd.Process.Kill(); err != nil && !errors.Is(err, os.ErrProcessDone) && !errors.Is(err, syscall.ESRCH) {
				t.Errorf("terminate private fixture child %d: %v", cmd.Process.Pid, err)
			}
			_ = cmd.Wait()
		}
	})
	child := &descendantsTestChild{cmd: cmd, stdin: stdin, stdout: bufio.NewReader(stdout)}
	if line, err := child.stdout.ReadString('\n'); err != nil || line != "ready\n" {
		t.Fatalf("child fixture %d did not start: %q, %v", cmd.Process.Pid, line, err)
	}
	if group == 0 {
		group = cmd.Process.Pid
	}
	info, err := InspectProcess(cmd.Process.Pid)
	if err != nil || info == nil || info.Zombie || info.ParentPID != os.Getpid() || info.ProcessGroupID != group {
		t.Fatalf("verify private child %d in group %d: %+v, %v", cmd.Process.Pid, group, info, err)
	}
	child.identity = info.Identity
	return child
}

func (child *descendantsTestChild) closeInput(t *testing.T) {
	t.Helper()
	if err := child.stdin.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestHostDescendantsHelper(t *testing.T) {
	switch mode := os.Getenv("CAFLEET_TEST_HOST_DESCENDANTS"); mode {
	case "":
		return
	case "ordinary":
		signal.Reset(syscall.SIGTERM)
	case "keep-after-term":
		notifications := make(chan os.Signal, 1)
		signal.Notify(notifications, syscall.SIGTERM)
		defer signal.Stop(notifications)
		go func() {
			<-notifications
			if _, err := io.WriteString(os.Stdout, "term\n"); err != nil {
				os.Exit(3)
			}
		}()
	default:
		t.Fatalf("invalid descendant fixture mode %q", mode)
	}
	if _, err := io.WriteString(os.Stdout, "ready\n"); err != nil {
		t.Fatal(err)
	}
	if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
		t.Fatal(err)
	}
	os.Exit(0)
}

func descendantsTestMembers(t *testing.T, group int, want ...ProcessIdentity) {
	t.Helper()
	got, err := LiveProcessGroupMembers(group)
	comparePID := func(a, b ProcessIdentity) int { return a.PID - b.PID }
	slices.SortFunc(got, comparePID)
	slices.SortFunc(want, comparePID)
	if err != nil || !slices.Equal(got, want) {
		t.Fatalf("live identities in private group %d = %+v, %v; want %+v", group, got, err, want)
	}
}

func descendantsTestWaitZombie(t *testing.T, want ProcessIdentity) {
	t.Helper()
	deadline := time.Now().Add(4 * time.Second)
	for {
		info, err := InspectProcess(want.PID)
		if err == nil && info != nil && info.Zombie && info.Identity == want {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("child never became an unreaped zombie: %+v, %v", info, err)
		}
		time.Sleep(2 * time.Millisecond)
	}
}

func descendantsTestSignalExit(t *testing.T, child *descendantsTestChild, want syscall.Signal) {
	t.Helper()
	err := child.cmd.Wait()
	var exit *exec.ExitError
	if !errors.As(err, &exit) {
		t.Fatalf("private child %d exit = %v, want %s", child.identity.PID, err, want)
	}
	status, ok := exit.Sys().(syscall.WaitStatus)
	if !ok || !status.Signaled() || status.Signal() != want {
		t.Fatalf("private child %d exit = %v, want %s", child.identity.PID, err, want)
	}
}

func descendantsTestOutcome(t *testing.T, outcome DescendantRecovery, err error, complete bool, diagnostic string) {
	t.Helper()
	var want []string
	if diagnostic != "" {
		want = []string{diagnostic}
	}
	if err != nil || outcome.Complete != complete || !slices.Equal(outcome.Diagnostics, want) {
		t.Fatalf("recovery outcome = %+v, %v; want complete=%t diagnostics=%q", outcome, err, complete, want)
	}
}
