//go:build darwin || linux

package runner

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/terminal"
	"golang.org/x/sys/unix"
)

const runnerProcessTestBudget = 5 * time.Second

func TestNativeProcessHostPinsAndReapsATermIgnoringChild(t *testing.T) {
	p := NewNativeProcessHost()
	spec := runnerProcessTestSpec(t, "ignore")
	identity := runnerProcessTestSpawn(t, p, spec)
	reader := runnerProcessTestReader(t, p)
	if got := runnerProcessTestLine(t, reader); got != "ready:32x104:two words:"+filepath.Base(spec.Cwd)+"\r\n" {
		t.Fatalf("PTY child startup bytes=%q", got)
	}
	info := runnerProcessTestInspect(t, identity.PID)
	if info.Identity != identity || info.ParentPID != os.Getpid() || info.ProcessGroupID != identity.PID {
		t.Fatalf("started child identity=%+v, pinned identity=%+v", info, identity)
	}
	if exit, err := p.TryWait(); err != nil || exit != nil {
		t.Fatalf("wait on live private child: exit=%v error=%v", exit, err)
	}
	if replacement, err := p.Spawn(spec, time.Now().Add(runnerProcessTestBudget)); err == nil || replacement.PID != 0 {
		t.Fatalf("second start returned identity=%+v error=%v", replacement, err)
	}
	if alive, err := p.Survivors(); err != nil || !alive {
		t.Fatalf("live process group evidence=%t error=%v", alive, err)
	}
	outcome := p.Terminate(runnerProcessTestDeadlines())
	runnerProcessTestOutcome(t, outcome, lifecycle.ChildExitSignal, int32(syscall.SIGKILL))
	runnerProcessTestReaped(t, identity.PID)
	if alive, err := p.Survivors(); err != nil || alive {
		t.Fatalf("survivors after verified cleanup=%t error=%v", alive, err)
	}
	exit, err := p.TryWait()
	if err != nil || exit == nil || *exit != *outcome.NativeExit {
		t.Fatalf("repeated wait lost actual exit: %+v, %v", exit, err)
	}
}

func TestNativeProcessHostFindsDescendantBeforeReapingLeader(t *testing.T) {
	p := NewNativeProcessHost()
	identity := runnerProcessTestSpawn(t, p, runnerProcessTestSpec(t, "leader"))
	reader := runnerProcessTestReader(t, p)
	if got := runnerProcessTestLine(t, reader); !strings.HasPrefix(got, "ready:32x104:two words:") {
		t.Fatalf("PTY leader startup bytes=%q", got)
	}
	runnerProcessTestWrite(t, p.Terminal(), "fork\n")
	if got := runnerProcessTestLine(t, reader); got != "fork\r\n" {
		t.Fatalf("PTY input echo=%q", got)
	}
	line := runnerProcessTestLine(t, reader)
	pidText, ok := strings.CutPrefix(strings.TrimSuffix(line, "\r\n"), "descendant:")
	pid, err := strconv.Atoi(pidText)
	if !ok || err != nil || pid <= 0 {
		t.Fatalf("invalid private descendant report %q", line)
	}
	descendant := runnerProcessTestInspect(t, pid)
	if descendant.Identity.PID != pid || descendant.ParentPID != identity.PID || descendant.ProcessGroupID != identity.PID {
		t.Fatalf("descendant does not belong to private leader: %+v", descendant)
	}
	t.Cleanup(func() {
		current, err := host.InspectProcess(pid)
		if err == nil && current != nil && !current.Zombie && current.Identity == descendant.Identity && current.ProcessGroupID == identity.PID {
			unix.Kill(pid, unix.SIGKILL)
		}
	})
	runnerProcessTestWrite(t, p.Terminal(), "exit\n")
	if got := runnerProcessTestLine(t, reader); got != "exit\r\n" {
		t.Fatalf("PTY exit input echo=%q", got)
	}
	if got := runnerProcessTestLine(t, reader); got != "leader-final\r\n" {
		t.Fatalf("PTY leader final bytes=%q", got)
	}
	const code int32 = 0
	exit := runnerProcessTestWait(t, p)
	if exit.Kind != lifecycle.ChildExitCode || exit.Value != code {
		t.Fatalf("leader exit=%+v, want code %d", exit, code)
	}
	runnerProcessTestReaped(t, identity.PID)
	if alive, err := p.Survivors(); err != nil || !alive {
		t.Fatalf("group survived with inherited PTY: survivors=%t error=%v", alive, err)
	}
	outcome := p.Terminate(runnerProcessTestDeadlines())
	runnerProcessTestOutcome(t, outcome, lifecycle.ChildExitCode, code)
	if current, err := host.InspectProcess(pid); err != nil || (current != nil && !current.Zombie && current.Identity == descendant.Identity) {
		t.Fatalf("pinned descendant remains live after termination: %+v, %v", current, err)
	}
}

func TestNativeProcessHostRejectsReplacementGenerationBeforeSignal(t *testing.T) {
	observations := &runnerProcessTestObservations{}
	p := newNativeProcessHost(observations)
	identity := runnerProcessTestSpawn(t, p, runnerProcessTestSpec(t, "ignore"))
	observations.child = identity
	reader := runnerProcessTestReader(t, p)
	if got := runnerProcessTestLine(t, reader); !strings.HasPrefix(got, "ready:32x104:two words:") {
		t.Fatalf("PTY child startup bytes=%q", got)
	}
	observations.replaced = true
	err := p.signalVerified(syscall.SIGTERM, time.Now().Add(time.Second))
	observations.replaced = false
	if err == nil || !strings.Contains(err.Error(), "generation") || observations.signals != 0 {
		t.Fatalf("replacement generation reached signalling: error=%v attempts=%d", err, observations.signals)
	}
	if current := runnerProcessTestInspect(t, identity.PID); current.Identity != identity {
		t.Fatalf("private child generation changed: %+v", current)
	}
}

type runnerProcessTestObservations struct {
	child    host.ProcessIdentity
	replaced bool
	signals  int
}

func (o *runnerProcessTestObservations) Inspect(pid int) (*host.ProcessInfo, error) {
	info, err := host.InspectProcess(pid)
	if o.replaced && info != nil && info.Identity == o.child {
		info.Identity.StartIdentity += "-replacement"
	}
	return info, err
}

func (o *runnerProcessTestObservations) Members(group int) ([]host.ProcessIdentity, error) {
	members, err := host.LiveProcessGroupMembers(group)
	if o.replaced {
		for i := range members {
			if members[i] == o.child {
				members[i].StartIdentity += "-replacement"
			}
		}
	}
	return members, err
}

func (o *runnerProcessTestObservations) Signal(process host.ProcessIdentity, sig syscall.Signal) error {
	o.signals++
	if o.replaced || process != o.child {
		return errors.New("fixture refused an unverified signal target")
	}
	info, err := host.InspectProcess(process.PID)
	if err != nil || info == nil || info.Identity != process || info.Zombie || info.ProcessGroupID != process.PID {
		return fmt.Errorf("fixture cannot verify its own signal target: %+v, %v", info, err)
	}
	return unix.Kill(process.PID, sig)
}

func runnerProcessTestSpec(t *testing.T, mode string) artifact.SpawnSpec {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	return artifact.SpawnSpec{
		Argv: []string{exe, "-test.run=^TestRunnerNativeProcessPrivateChild$", "--", mode}, Cwd: root,
		Environment: [][2]string{{"CAFLEET_TEST_RUNNER_VALUE", "two words"}}, Size: artifact.TerminalSize{Rows: 32, Cols: 104},
	}
}

func runnerProcessTestSpawn(t *testing.T, p *NativeProcessHost, spec artifact.SpawnSpec) host.ProcessIdentity {
	t.Helper()
	t.Cleanup(func() { p.Terminate(runnerProcessTestDeadlines()) })
	identity, err := p.Spawn(spec, time.Now().Add(runnerProcessTestBudget))
	if err != nil || identity.PID <= 0 || identity.StartIdentity == "" || p.Terminal() == nil {
		t.Fatalf("spawn identity=%+v error=%v", identity, err)
	}
	return identity
}

func runnerProcessTestDeadlines() lifecycle.ShutdownDeadlines {
	return lifecycle.NewShutdownDeadlines(time.Now(), 500*time.Millisecond)
}

func runnerProcessTestOutcome(t *testing.T, outcome lifecycle.ShutdownOutcome, kind lifecycle.ChildExitKind, value int32) {
	t.Helper()
	want := lifecycle.ChildExit{Kind: kind, Value: value}
	if outcome.CleanupState != "complete" || outcome.NativeExit == nil || *outcome.NativeExit != want || len(outcome.Diagnostics) != 0 {
		t.Fatalf("shutdown outcome=%+v, want complete with exit %+v", outcome, want)
	}
}

func runnerProcessTestInspect(t *testing.T, pid int) *host.ProcessInfo {
	t.Helper()
	info, err := host.InspectProcess(pid)
	if err != nil || info == nil || info.Zombie {
		t.Fatalf("private process %d unavailable: %+v, %v", pid, info, err)
	}
	return info
}

func runnerProcessTestReaped(t *testing.T, pid int) {
	t.Helper()
	var status unix.WaitStatus
	if result, err := unix.Wait4(pid, &status, unix.WNOHANG, nil); !errors.Is(err, unix.ECHILD) {
		t.Fatalf("native PID %d was not reaped by the owner: wait PID=%d status=%v error=%v", pid, result, status, err)
	}
}

func runnerProcessTestWait(t *testing.T, p *NativeProcessHost) *lifecycle.ChildExit {
	t.Helper()
	timer := time.NewTimer(runnerProcessTestBudget)
	defer timer.Stop()
	tick := time.NewTicker(5 * time.Millisecond)
	defer tick.Stop()
	for {
		exit, err := p.TryWait()
		if err != nil {
			t.Fatal(err)
		}
		if exit != nil {
			return exit
		}
		select {
		case <-timer.C:
			t.Fatal("private process did not produce exit evidence")
		case <-tick.C:
		}
	}
}

type runnerProcessTestInput struct {
	session  *terminal.PTYSession
	deadline time.Time
}

func (in runnerProcessTestInput) Read(p []byte) (int, error) {
	for {
		if !time.Now().Before(in.deadline) {
			return 0, os.ErrDeadlineExceeded
		}
		n, err := in.session.TryRead(p)
		if n == 0 && (errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EINTR)) {
			time.Sleep(time.Millisecond)
			continue
		}
		return n, err
	}
}

func runnerProcessTestReader(t *testing.T, p *NativeProcessHost) *bufio.Reader {
	t.Helper()
	return bufio.NewReader(runnerProcessTestInput{session: p.Terminal(), deadline: time.Now().Add(runnerProcessTestBudget)})
}

func runnerProcessTestLine(t *testing.T, reader *bufio.Reader) string {
	t.Helper()
	line, err := reader.ReadString('\n')
	if err != nil {
		t.Fatalf("private PTY read %q: %v", line, err)
	}
	return line
}

func runnerProcessTestWrite(t *testing.T, session *terminal.PTYSession, text string) {
	t.Helper()
	deadline := time.Now().Add(runnerProcessTestBudget)
	for pending := []byte(text); len(pending) > 0; {
		if !time.Now().Before(deadline) {
			t.Fatal(os.ErrDeadlineExceeded)
		}
		n, err := session.TryWrite(pending)
		pending = pending[n:]
		if errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EINTR) {
			time.Sleep(time.Millisecond)
			continue
		}
		if err != nil || n == 0 {
			t.Fatalf("private PTY write: %v", err)
		}
	}
}

func TestRunnerNativeProcessPrivateChild(t *testing.T) {
	if len(os.Args) < 4 || os.Args[len(os.Args)-2] != "--" {
		return
	}
	watchdog := time.AfterFunc(3*runnerProcessTestBudget, func() { os.Exit(93) })
	defer watchdog.Stop()
	mode := os.Args[len(os.Args)-1]
	signal.Ignore(syscall.SIGTERM, syscall.SIGHUP)
	if mode == "descendant" {
		pipe := os.NewFile(3, "ready")
		if _, err := pipe.Write([]byte{'R'}); err != nil {
			t.Fatal(err)
		}
		pipe.Close()
		time.Sleep(4 * runnerProcessTestBudget)
		t.Fatal("private descendant outlived its watchdog")
	}
	size, err := terminal.ReadSize(os.Stdin)
	if err != nil {
		t.Fatal(err)
	}
	cwd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	fmt.Printf("ready:%dx%d:%s:%s\n", size.Rows, size.Cols, os.Getenv("CAFLEET_TEST_RUNNER_VALUE"), filepath.Base(cwd))
	input := bufio.NewReader(os.Stdin)
	switch mode {
	case "ignore":
		if line, err := input.ReadString('\n'); err != nil || line != "exit\n" {
			t.Fatalf("private child read %q: %v", line, err)
		}
	case "leader":
		if line, err := input.ReadString('\n'); err != nil || line != "fork\n" {
			t.Fatalf("private leader read %q: %v", line, err)
		}
		descendant := runnerProcessTestStartDescendant(t)
		fmt.Printf("descendant:%d\n", descendant.Process.Pid)
		if line, err := input.ReadString('\n'); err != nil || line != "exit\n" {
			descendant.Process.Kill()
			descendant.Wait()
			t.Fatalf("private leader read %q: %v", line, err)
		}
		fmt.Fprintln(os.Stderr, "leader-final")
	default:
		t.Fatalf("unknown private runner child mode %q", mode)
	}
	os.Exit(0)
}

func runnerProcessTestStartDescendant(t *testing.T) *exec.Cmd {
	t.Helper()
	ready, report, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer ready.Close()
	defer report.Close()
	cmd := exec.Command(os.Args[0], "-test.run=^TestRunnerNativeProcessPrivateChild$", "--", "descendant")
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	cmd.ExtraFiles = []*os.File{report}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	success := false
	defer func() {
		if !success {
			cmd.Process.Kill()
			cmd.Wait()
		}
	}()
	if err := report.Close(); err != nil {
		t.Fatal(err)
	}
	if err := ready.SetReadDeadline(time.Now().Add(runnerProcessTestBudget)); err != nil {
		t.Fatal(err)
	}
	var marker [1]byte
	if _, err := io.ReadFull(ready, marker[:]); err != nil || marker[0] != 'R' {
		t.Fatalf("private descendant readiness: %v, %q", err, marker)
	}
	success = true
	return cmd
}
