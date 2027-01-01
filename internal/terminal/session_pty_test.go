//go:build darwin || linux

package terminal

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/host"
	"golang.org/x/sys/unix"
)

const sessionPTYExitCode = 23
const ptyProbeTimeout = 5 * time.Second

func TestPTYSessionHandoffPreservesBytesAndLiveResize(t *testing.T) {
	session := sessionPTYPrepare(t, 24, 80)
	cmd := sessionPTYCommand(t, "resize")
	child := sessionPTYStart(t, session, cmd)
	deadline := time.Now().Add(ptyProbeTimeout)
	sessionPTYRead(t, session, deadline, "initial:24x80\r\n")

	process, err := host.InspectProcess(cmd.Process.Pid)
	if err != nil || process == nil || process.Zombie || process.Identity.PID != cmd.Process.Pid ||
		process.ParentPID != os.Getpid() || process.ProcessGroupID != cmd.Process.Pid || process.Identity.StartIdentity == "" {
		t.Fatalf("started native process identity=%+v error=%v", process, err)
	}
	if matches, err := process.Identity.Matches(); err != nil || !matches {
		t.Fatalf("started process generation matches=%t error=%v", matches, err)
	}
	duplicate := sessionPTYCommand(t, "signal")
	if err := session.Start(duplicate); err == nil || duplicate.Process != nil {
		if duplicate.Process != nil {
			duplicate.Process.Kill()
			duplicate.Wait()
		}
		t.Fatalf("PTY admitted a second child: %v", err)
	}
	if err := session.Resize(0, 132); err == nil {
		t.Fatal("accepted zero terminal rows")
	}
	sessionPTYWrite(t, session, deadline, "geometry\n")
	sessionPTYRead(t, session, deadline, "geometry\r\nunchanged:24x80\r\n")

	if err := session.Resize(43, 132); err != nil {
		t.Fatal(err)
	}
	sessionPTYWrite(t, session, deadline, "finish literal ;$\n")
	sessionPTYRead(t, session, deadline, "finish literal ;$\r\nresized:43x132\r\n\x1b[32mfinal\x1b[0m")
	status := sessionPTYWait(t, child)
	if !status.Exited() || status.ExitStatus() != sessionPTYExitCode {
		t.Fatalf("caller observed exit %v, want code %d", status, sessionPTYExitCode)
	}
	sessionPTYReleaseSlave(t, session, deadline)
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	if err := session.Close(); err != nil {
		t.Fatalf("second close: %v", err)
	}
	if _, err := session.TryWrite([]byte("after close")); err == nil {
		t.Fatal("closed PTY accepted a write")
	}
}

func TestPTYSessionRetriesFailedStartAndHandsOffSignalExit(t *testing.T) {
	if invalid, err := PreparePTY(24, 0); invalid != nil || err == nil {
		if invalid != nil {
			invalid.Close()
		}
		t.Fatalf("invalid prepared PTY=%v error=%v", invalid, err)
	}
	session := sessionPTYPrepare(t, 24, 80)
	if err := session.Resize(37, 101); err != nil {
		t.Fatal(err)
	}
	bad := sessionPTYCommand(t, "signal")
	bad.Dir = filepath.Join(t.TempDir(), "missing")
	if err := session.Start(bad); err == nil || bad.Process != nil {
		if bad.Process != nil {
			bad.Process.Kill()
			bad.Wait()
		}
		t.Fatalf("invalid cwd started a child: %v", err)
	}
	cmd := sessionPTYCommand(t, "signal")
	child := sessionPTYStart(t, session, cmd)
	deadline := time.Now().Add(ptyProbeTimeout)
	sessionPTYRead(t, session, deadline, "signal-ready:37x101\r\n")
	process, err := host.InspectProcess(cmd.Process.Pid)
	if err != nil || process == nil || process.Zombie || process.ParentPID != os.Getpid() || process.Identity.PID != cmd.Process.Pid {
		t.Fatalf("cannot verify private signal target: %+v, %v", process, err)
	}
	if err := cmd.Process.Signal(syscall.SIGTERM); err != nil {
		t.Fatal(err)
	}
	status := sessionPTYWait(t, child)
	if !status.Signaled() || status.Signal() != syscall.SIGTERM {
		t.Fatalf("caller observed exit %v, want signal %v", status, syscall.SIGTERM)
	}
	sessionPTYReleaseSlave(t, session, deadline)
}

type sessionPTYChild struct {
	cmd     *exec.Cmd
	done    chan struct{}
	waitErr error
}

func sessionPTYPrepare(t *testing.T, rows, cols uint16) *PTYSession {
	t.Helper()
	session, err := PreparePTY(rows, cols)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := session.Close(); err != nil {
			t.Error(err)
		}
	})
	return session
}

func sessionPTYCommand(t *testing.T, mode string) *exec.Cmd {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(exe, "-test.run=^TestPTYSessionPrivateChild$", "--", mode)
	cmd.Env = []string{}
	cmd.Dir = t.TempDir()
	return cmd
}

func sessionPTYStart(t *testing.T, session *PTYSession, cmd *exec.Cmd) *sessionPTYChild {
	t.Helper()
	if err := session.Start(cmd); err != nil {
		t.Fatal(err)
	}
	child := &sessionPTYChild{cmd: cmd, done: make(chan struct{})}
	go func() {
		child.waitErr = cmd.Wait()
		close(child.done)
	}()
	t.Cleanup(func() {
		select {
		case <-child.done:
			return
		default:
		}
		if err := cmd.Process.Kill(); err != nil && !errors.Is(err, os.ErrProcessDone) {
			t.Error(err)
		}
		select {
		case <-child.done:
		case <-time.After(ptyProbeTimeout):
			t.Error("private PTY child was not reaped after cleanup")
		}
	})
	return child
}

func sessionPTYWait(t *testing.T, child *sessionPTYChild) syscall.WaitStatus {
	t.Helper()
	select {
	case <-child.done:
	case <-time.After(ptyProbeTimeout):
		t.Fatal("private PTY child did not exit")
	}
	if child.cmd.ProcessState == nil {
		t.Fatalf("caller wait did not reap child: %v", child.waitErr)
	}
	status, ok := child.cmd.ProcessState.Sys().(syscall.WaitStatus)
	if !ok {
		t.Fatalf("unexpected child status type: %T", child.cmd.ProcessState.Sys())
	}
	return status
}

func sessionPTYRead(t *testing.T, session *PTYSession, deadline time.Time, want string) {
	t.Helper()
	got := make([]byte, len(want))
	for offset := 0; offset < len(got); {
		if !time.Now().Before(deadline) {
			t.Fatal(os.ErrDeadlineExceeded)
		}
		n, err := session.TryRead(got[offset:])
		offset += n
		if errors.Is(err, unix.EINTR) || errors.Is(err, unix.EAGAIN) {
			time.Sleep(time.Millisecond)
			continue
		}
		if err != nil || n == 0 {
			t.Fatalf("PTY stream stopped after %q: %v", got[:offset], err)
		}
	}
	if !bytes.Equal(got, []byte(want)) {
		t.Fatalf("PTY output %q, want %q", got, want)
	}
}

func sessionPTYWrite(t *testing.T, session *PTYSession, deadline time.Time, text string) {
	t.Helper()
	for remaining := []byte(text); len(remaining) > 0; {
		if !time.Now().Before(deadline) {
			t.Fatal(os.ErrDeadlineExceeded)
		}
		n, err := session.TryWrite(remaining)
		remaining = remaining[n:]
		if errors.Is(err, unix.EINTR) || errors.Is(err, unix.EAGAIN) {
			time.Sleep(time.Millisecond)
			continue
		}
		if err != nil || n == 0 {
			t.Fatalf("PTY write made no progress: %v", err)
		}
	}
}

func sessionPTYReleaseSlave(t *testing.T, session *PTYSession, deadline time.Time) {
	t.Helper()
	if err := session.CloseSlave(); err != nil {
		t.Fatal(err)
	}
	var extra [128]byte
	for time.Now().Before(deadline) {
		n, err := session.TryRead(extra[:])
		if n == 0 && errors.Is(err, io.EOF) {
			return
		}
		if n != 0 || !(errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EINTR)) {
			t.Fatalf("after slave release read %q, error=%v, want EOF", extra[:n], err)
		}
		time.Sleep(time.Millisecond)
	}
	t.Fatal("PTY did not reach EOF after slave release")
}

func TestPTYSessionPrivateChild(t *testing.T) {
	if len(os.Args) < 4 || os.Args[len(os.Args)-2] != "--" {
		return
	}
	watchdog := time.AfterFunc(3*ptyProbeTimeout, func() { os.Exit(93) })
	defer watchdog.Stop()
	group, err := unix.IoctlGetInt(int(os.Stdin.Fd()), unix.TIOCGPGRP)
	if err != nil || group != os.Getpid() {
		t.Fatalf("foreground terminal group=%d error=%v, want own PID %d", group, err, os.Getpid())
	}
	sid, err := unix.Getsid(0)
	if err != nil || sid != os.Getpid() {
		t.Fatalf("terminal session=%d error=%v, want own PID %d", sid, err, os.Getpid())
	}
	if os.Args[len(os.Args)-1] == "signal" {
		sessionPTYReportSize(t, os.Stdout, "signal-ready")
		var input [1]byte
		_, err := io.ReadFull(os.Stdin, input[:])
		t.Fatalf("signal fixture should remain readable until terminated: %v", err)
	}
	resizeSignal := make(chan os.Signal, 1)
	signal.Notify(resizeSignal, syscall.SIGWINCH)
	defer signal.Stop(resizeSignal)
	sessionPTYReportSize(t, os.Stdout, "initial")
	sessionPTYReadChildInput(t, "geometry\n")
	sessionPTYReportSize(t, os.Stdout, "unchanged")
	sessionPTYReadChildInput(t, "finish literal ;$\n")
	select {
	case <-resizeSignal:
	case <-time.After(ptyProbeTimeout):
		t.Fatal("child did not receive SIGWINCH for live resize")
	}
	sessionPTYReportSize(t, os.Stderr, "resized")
	writePTYProbeBytes(t, os.Stdout, []byte("\x1b[32mfinal\x1b[0m"))
	os.Exit(sessionPTYExitCode)
}

func sessionPTYReadChildInput(t *testing.T, want string) {
	t.Helper()
	got := make([]byte, len(want))
	if _, err := io.ReadFull(os.Stdin, got); err != nil || string(got) != want {
		t.Fatalf("child read %q error=%v, want %q", got, err, want)
	}
}

func sessionPTYReportSize(t *testing.T, out *os.File, label string) {
	t.Helper()
	size, err := ReadSize(out)
	if err != nil {
		t.Fatal(err)
	}
	writePTYProbeBytes(t, out, []byte(fmt.Sprintf("%s:%dx%d\n", label, size.Rows, size.Cols)))
}

func writePTYProbeBytes(t *testing.T, target *os.File, data []byte) {
	t.Helper()
	if n, err := target.Write(data); err != nil || n != len(data) {
		t.Fatalf("write to %s: %d of %d bytes, error = %v", target.Name(), n, len(data), err)
	}
}
