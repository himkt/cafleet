//go:build darwin || linux

package runner

import (
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"os/exec"
	"slices"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/terminal"
)

type nativeProcessObservations interface {
	Inspect(pid int) (*host.ProcessInfo, error)
	Members(group int) ([]host.ProcessIdentity, error)
	Signal(process host.ProcessIdentity, signal syscall.Signal) error
}

type NativeProcessHost struct {
	observations nativeProcessObservations
	child        *exec.Cmd
	terminal     *terminal.PTYSession
	leader       host.ProcessIdentity
	owned        map[int]host.ProcessIdentity
	groupClosed  bool
	exit         *lifecycle.ChildExit
	waited       bool
	waitError    error
	reapError    error
	shutdown     *lifecycle.ShutdownDeadlines
	signalUntil  time.Time
}

func NewNativeProcessHost() *NativeProcessHost {
	process := newNativeProcessHost(nil)
	process.observations = systemNativeObservations{process: process}
	return process
}

func newNativeProcessHost(observations nativeProcessObservations) *NativeProcessHost {
	return &NativeProcessHost{observations: observations, owned: make(map[int]host.ProcessIdentity)}
}

type systemNativeObservations struct{ process *NativeProcessHost }

func (systemNativeObservations) Inspect(pid int) (*host.ProcessInfo, error) {
	info, err := host.InspectProcess(pid)
	if err != nil {
		current, probeErr := host.InspectProcess(pid)
		if probeErr == nil && (current == nil || current.Zombie) {
			return current, nil
		}
	}
	return info, err
}

func (systemNativeObservations) Members(group int) ([]host.ProcessIdentity, error) {
	return host.LiveProcessGroupMembers(group)
}

func (native systemNativeObservations) Signal(process host.ProcessIdentity, signal syscall.Signal) error {
	return host.SignalVerifiedProcess(process, native.process.leader.PID, signal, native.process.signalUntil)
}

func (process *NativeProcessHost) Spawn(spec artifact.SpawnSpec, deadline time.Time) (host.ProcessIdentity, error) {
	if process.child != nil {
		return host.ProcessIdentity{}, errors.New("native child was already started")
	}
	if !time.Now().Before(deadline) {
		return host.ProcessIdentity{}, os.ErrDeadlineExceeded
	}
	if len(spec.Argv) == 0 || spec.Argv[0] == "" {
		return host.ProcessIdentity{}, errors.New("native argv requires an executable")
	}
	if process.terminal == nil {
		session, err := terminal.PreparePTY(spec.Size.Rows, spec.Size.Cols)
		if err != nil {
			return host.ProcessIdentity{}, err
		}
		process.terminal = session
	} else if err := process.terminal.Resize(spec.Size.Rows, spec.Size.Cols); err != nil {
		return host.ProcessIdentity{}, err
	}
	cmd := &exec.Cmd{Path: spec.Argv[0], Args: slices.Clone(spec.Argv), Dir: spec.Cwd}
	cmd.Env = cmd.Environ()
	for _, pair := range spec.Environment {
		cmd.Env = append(cmd.Env, pair[0]+"="+pair[1])
	}
	if !time.Now().Before(deadline) {
		return host.ProcessIdentity{}, os.ErrDeadlineExceeded
	}
	if err := process.terminal.Start(cmd); err != nil {
		return host.ProcessIdentity{}, fmt.Errorf("native child spawn failed: %w", err)
	}
	process.child = cmd
	info, err := process.inspectChild()
	if err != nil {
		return host.ProcessIdentity{}, err
	}
	if err := process.pinLeader(info); err != nil {
		return host.ProcessIdentity{}, err
	}
	if _, _, err := process.refreshGroup(); err != nil {
		return host.ProcessIdentity{}, err
	}
	if !time.Now().Before(deadline) {
		return host.ProcessIdentity{}, os.ErrDeadlineExceeded
	}
	return process.leader, nil
}

func (process *NativeProcessHost) Terminal() *terminal.PTYSession { return process.terminal }

func (process *NativeProcessHost) inspectChild() (*host.ProcessInfo, error) {
	pid := process.child.Process.Pid
	info, err := process.observations.Inspect(pid)
	if err != nil {
		return nil, err
	}
	if info == nil || info.Identity.PID != pid || info.ParentPID != os.Getpid() || info.Identity.StartIdentity == "" {
		return nil, errors.New("native child generation is unavailable")
	}
	if process.leader.PID != 0 && info.Identity != process.leader {
		return nil, errors.New("native child generation changed before reaping")
	}
	return info, nil
}

func (process *NativeProcessHost) pinLeader(info *host.ProcessInfo) error {
	if info.ProcessGroupID != info.Identity.PID && !(info.Zombie && info.ProcessGroupID == 0) {
		return errors.New("native child does not own the PTY process group")
	}
	process.leader = info.Identity
	process.owned[info.Identity.PID] = info.Identity
	return nil
}

func (process *NativeProcessHost) TryWait() (*lifecycle.ChildExit, error) {
	if process.waited || process.child == nil {
		return process.recordedExit(), process.waitError
	}
	info, err := process.inspectChild()
	// Darwin can stop exposing live credentials before the process becomes a zombie.
	if errors.Is(err, syscall.ESRCH) {
		return nil, nil
	}
	if err != nil || !info.Zombie {
		return nil, err
	}
	if process.leader.PID == 0 {
		process.reapError = process.pinLeader(info)
	}
	if process.reapError == nil {
		_, _, err := process.refreshGroup()
		if errors.Is(err, syscall.ESRCH) {
			return nil, nil
		}
		process.reapError = err
	}
	process.waited = true
	if err := process.child.Wait(); err != nil {
		var exit *exec.ExitError
		if !errors.As(err, &exit) {
			process.waitError = errors.Join(process.reapError, err)
			return nil, process.waitError
		}
	}
	status, ok := process.child.ProcessState.Sys().(syscall.WaitStatus)
	switch {
	case ok && status.Exited():
		process.exit = &lifecycle.ChildExit{Kind: lifecycle.ChildExitCode, Value: int32(status.ExitStatus())}
	case ok && status.Signaled():
		process.exit = &lifecycle.ChildExit{Kind: lifecycle.ChildExitSignal, Value: int32(status.Signal())}
	default:
		process.waitError = errors.Join(process.reapError, errors.New("native child returned an unknown exit status"))
		return nil, process.waitError
	}
	return process.recordedExit(), process.reapError
}

func (process *NativeProcessHost) recordedExit() *lifecycle.ChildExit {
	if process.exit == nil {
		return nil
	}
	exit := *process.exit
	return &exit
}

func (process *NativeProcessHost) refreshGroup() (members []host.ProcessIdentity, outside bool, err error) {
	if process.child == nil || process.groupClosed {
		return nil, false, nil
	}
	group := process.leader.PID
	if group == 0 {
		return nil, false, errors.New("native process group has no pinned generation")
	}
	members, err = process.observations.Members(group)
	if err != nil {
		return nil, false, err
	}
	anchored := false
	var knownLive []host.ProcessIdentity
	for _, pinned := range process.owned {
		current, err := process.observations.Inspect(pinned.PID)
		if err != nil {
			return nil, false, err
		}
		if current == nil {
			continue
		}
		if current.Identity != pinned {
			if current.ProcessGroupID == group || pinned == process.leader && !process.waited {
				return nil, false, fmt.Errorf("owned process %d changed generation", pinned.PID)
			}
			continue
		}
		if current.ProcessGroupID == group || current.Zombie && pinned == process.leader && !process.waited {
			anchored = true
			if !current.Zombie {
				knownLive = append(knownLive, pinned)
			}
		} else if !current.Zombie {
			outside = true
		}
	}
	if len(members) != 0 && !anchored {
		members, err = process.observations.Members(group)
		if err != nil {
			return nil, false, err
		}
		if len(members) != 0 {
			return nil, false, errors.New("owned process group lost its pinned generation")
		}
	}
	for _, member := range members {
		if pinned, ok := process.owned[member.PID]; ok && member != pinned {
			return nil, false, fmt.Errorf("owned process %d changed generation", member.PID)
		}
	}
	for _, member := range members {
		process.owned[member.PID] = member
	}
	for _, pinned := range knownLive {
		if !slices.Contains(members, pinned) {
			members = append(members, pinned)
		}
	}
	if len(members) == 0 && !outside && process.exit != nil {
		process.groupClosed = true
	}
	return members, outside, nil
}

func (process *NativeProcessHost) Survivors() (bool, error) {
	if process.reapError != nil {
		return false, process.reapError
	}
	members, outside, err := process.refreshGroup()
	return len(members) != 0 || outside, err
}

func (process *NativeProcessHost) SignalVerified(signal syscall.Signal) error {
	return process.signalVerified(signal, time.Now().Add(time.Duration(math.MaxInt64)))
}

func (process *NativeProcessHost) signalVerified(signal syscall.Signal, deadline time.Time) error {
	if !time.Now().Before(deadline) {
		return os.ErrDeadlineExceeded
	}
	members, outside, err := process.refreshGroup()
	if err != nil {
		return err
	}
	process.signalUntil = deadline
	var failures error
	for _, member := range members {
		if !time.Now().Before(deadline) {
			return errors.Join(failures, os.ErrDeadlineExceeded)
		}
		current, err := process.observations.Inspect(member.PID)
		if err != nil {
			return errors.Join(failures, err)
		}
		if current == nil || current.Zombie {
			continue
		}
		if current.Identity != member || current.ProcessGroupID != process.leader.PID {
			return errors.Join(failures, fmt.Errorf("owned process %d changed generation or group before signalling", member.PID))
		}
		failures = errors.Join(failures, process.observations.Signal(member, signal))
	}
	if outside {
		failures = errors.Join(failures, errors.New("owned process left its verified process group"))
	}
	return failures
}

func (process *NativeProcessHost) Terminate(deadlines lifecycle.ShutdownDeadlines) lifecycle.ShutdownOutcome {
	if process.shutdown == nil {
		process.shutdown = &deadlines
	}
	deadline := *process.shutdown
	var diagnostics []string
	note := func(err error) {
		if err != nil && !slices.Contains(diagnostics, err.Error()) {
			diagnostics = append(diagnostics, err.Error())
		}
	}
	if process.child != nil {
		if time.Now().Before(deadline.ChildDeadline()) {
			note(process.signalVerified(syscall.SIGTERM, deadline.ChildDeadline()))
		}
		note(process.waitForNativeExit(deadline.ChildDeadline(), true))
		alive, err := process.Survivors()
		note(err)
		if time.Now().Before(deadline.DisplayDeadline()) {
			if process.leader.PID == 0 && !process.waited {
				// The unreaped child is still owned directly even if its group could not be pinned.
				if err := process.child.Process.Kill(); !errors.Is(err, os.ErrProcessDone) {
					note(err)
				}
			} else if alive || process.exit == nil {
				note(process.signalVerified(syscall.SIGKILL, deadline.DisplayDeadline()))
			}
		}
	}
	if process.terminal != nil {
		note(process.terminal.Close())
	}
	if process.child != nil {
		note(process.waitForNativeExit(deadline.DisplayDeadline(), false))
		if process.exit == nil {
			note(errors.New("native exit remains unconfirmed"))
		}
		alive, err := process.Survivors()
		note(err)
		if alive {
			note(errors.New("owned descendants remain unconfirmed"))
		}
	}
	return lifecycle.NewShutdownOutcome(process.exit, diagnostics)
}

func (process *NativeProcessHost) waitForNativeExit(deadline time.Time, drain bool) error {
	const interval = 5 * time.Millisecond
	for time.Now().Before(deadline) {
		if drain {
			if err := process.drainNative(deadline); err != nil {
				return err
			}
		}
		exit, err := process.TryWait()
		if err != nil {
			return err
		}
		if exit != nil {
			alive, err := process.Survivors()
			if !errors.Is(err, syscall.ESRCH) && (err != nil || !alive) {
				if drain && err == nil {
					return process.drainNative(deadline)
				}
				return err
			}
		}
		time.Sleep(min(interval, time.Until(deadline)))
	}
	return nil
}

func (process *NativeProcessHost) drainNative(deadline time.Time) error {
	var buffer [16 * 1024]byte
	for range 8 {
		if !time.Now().Before(deadline) {
			return nil
		}
		if _, err := process.terminal.TryRead(buffer[:]); err != nil {
			if errors.Is(err, syscall.EINTR) {
				continue
			}
			if errors.Is(err, syscall.EAGAIN) || errors.Is(err, io.EOF) {
				return nil
			}
			return fmt.Errorf("drain native terminal: %w", err)
		}
	}
	return nil
}
