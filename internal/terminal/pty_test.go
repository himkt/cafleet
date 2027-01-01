//go:build darwin || linux

package terminal

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"io"
	"os"
	"os/exec"
	"sync"
	"syscall"
	"testing"
	"time"
)

const (
	ptyProbeTimeout = 5 * time.Second
	ptyChildExit    = 17
	ptyFinalOutput  = "stdout: ready\r\nstderr: final!"
)

func TestRunPTYKeepsFinalOutput(t *testing.T) {
	for iteration := 1; iteration <= 50; iteration++ {
		cmd := ptyChildCommand(t, "final")
		var display ptyTestCapture
		result := awaitPTYProbe(t, startPTYProbe(t, cmd, &display))
		if result.err != nil || result.code != ptyChildExit || display.output() != ptyFinalOutput {
			t.Fatalf("iteration %d: status = %d, error = %v, output = %q; want status %d and %q",
				iteration, result.code, result.err, display.output(), ptyChildExit, ptyFinalOutput)
		}
		checkPTYReaped(t, cmd, ptyChildExit)
	}
}

func TestRunPTYFinishesWithAnOpenSlaveInDescendant(t *testing.T) {
	hold, release := ptyTestPipe(t)
	cmd := ptyChildCommand(t, "descendant", hold)
	var display ptyTestCapture
	result := awaitPTYProbe(t, startPTYProbe(t, cmd, &display))
	if result.err != nil || result.code != ptyChildExit || display.output() != ptyFinalOutput {
		t.Fatalf("status = %d, error = %v, output = %q; want status %d and %q",
			result.code, result.err, display.output(), ptyChildExit, ptyFinalOutput)
	}
	checkPTYReaped(t, cmd, ptyChildExit)

	if err := hold.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := release.Write([]byte{1}); err != nil {
		t.Fatalf("release held slave in descendant: %v", err)
	}
}

func TestRunPTYDrainsHighVolumeWhileDisplayStalled(t *testing.T) {
	progress, report := ptyTestPipe(t)
	cmd := ptyChildCommand(t, "burst", report)
	display := newStalledPTYDisplay(t)
	done := startPTYProbe(t, cmd, display)
	awaitPTYDisplay(t, display)

	if err := progress.SetReadDeadline(time.Now().Add(ptyProbeTimeout)); err != nil {
		t.Fatal(err)
	}
	var marker [1]byte
	if _, err := io.ReadFull(progress, marker[:]); err != nil || marker[0] != 1 {
		t.Fatalf("child did not finish writing its burst while display was stalled: marker = %v, error = %v", marker, err)
	}
	display.unblock()
	result := awaitPTYProbe(t, done)
	if result.err != nil || result.code != ptyChildExit {
		t.Fatalf("status = %d, error = %v; want status %d", result.code, result.err, ptyChildExit)
	}
	checkPTYReaped(t, cmd, ptyChildExit)
	got := display.output()
	want := string(ptyBurst()) + ptyFinalOutput
	if got != want {
		t.Fatalf("display output differs from the ordered %d-byte burst and final output, got %d bytes", len(want), len(got))
	}
}

func TestRunPTYCancellationReapsChildWhileDisplayStalled(t *testing.T) {
	hold, _ := ptyTestPipe(t)
	cmd := ptyChildCommand(t, "wait", hold)
	display := newStalledPTYDisplay(t)
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	done := runPTYProbe(ctx, cmd, display)
	awaitPTYDisplay(t, display)

	cancel()
	result := awaitPTYProbe(t, done)
	if !errors.Is(result.err, context.Canceled) {
		t.Fatalf("canceled run: status = %d, error = %v; want context.Canceled", result.code, result.err)
	}
	checkPTYReaped(t, cmd, -1)
	if result.code != cmd.ProcessState.ExitCode() {
		t.Fatalf("canceled run returned status %d, reaped child exited with %d", result.code, cmd.ProcessState.ExitCode())
	}
}

type ptyProbeResult struct {
	code int
	err  error
}

func startPTYProbe(t *testing.T, cmd *exec.Cmd, display io.Writer) <-chan ptyProbeResult {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 2*ptyProbeTimeout)
	t.Cleanup(cancel)
	return runPTYProbe(ctx, cmd, display)
}

func runPTYProbe(ctx context.Context, cmd *exec.Cmd, display io.Writer) <-chan ptyProbeResult {
	done := make(chan ptyProbeResult, 1)
	go func() {
		code, err := RunPTY(ctx, cmd, display)
		done <- ptyProbeResult{code: code, err: err}
	}()
	return done
}

func awaitPTYProbe(t *testing.T, done <-chan ptyProbeResult) ptyProbeResult {
	t.Helper()
	timer := time.NewTimer(ptyProbeTimeout)
	defer timer.Stop()
	var result ptyProbeResult
	select {
	case result = <-done:
	case <-timer.C:
		t.Fatal("RunPTY did not return before the watchdog")
	}
	return result
}

func checkPTYReaped(t *testing.T, cmd *exec.Cmd, status int) {
	t.Helper()
	if cmd.ProcessState == nil || cmd.ProcessState.ExitCode() != status {
		t.Fatalf("reaped child state = %v; want exit status %d", cmd.ProcessState, status)
	}
}

type ptyTestCapture struct {
	mu    sync.Mutex
	bytes bytes.Buffer
}

func (c *ptyTestCapture) Write(p []byte) (int, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.bytes.Write(p)
}

func (c *ptyTestCapture) output() string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.bytes.String()
}

type stalledPTYDisplay struct {
	ptyTestCapture
	started chan struct{}
	release chan struct{}
	start   sync.Once
	unblock func()
}

func newStalledPTYDisplay(t *testing.T) *stalledPTYDisplay {
	release := make(chan struct{})
	display := &stalledPTYDisplay{
		started: make(chan struct{}),
		release: release,
		unblock: sync.OnceFunc(func() { close(release) }),
	}
	t.Cleanup(display.unblock)
	return display
}

func (d *stalledPTYDisplay) Write(p []byte) (int, error) {
	d.start.Do(func() { close(d.started) })
	<-d.release
	return d.ptyTestCapture.Write(p)
}

func awaitPTYDisplay(t *testing.T, display *stalledPTYDisplay) {
	t.Helper()
	timer := time.NewTimer(ptyProbeTimeout)
	defer timer.Stop()
	select {
	case <-display.started:
	case <-timer.C:
		t.Fatal("display received no write before the watchdog")
	}
}

func ptyTestPipe(t *testing.T) (*os.File, *os.File) {
	t.Helper()
	read, write, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		read.Close()
		write.Close()
	})
	return read, write
}

func ptyChildCommand(t *testing.T, mode string, extraFiles ...*os.File) *exec.Cmd {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(exe, "-test.run=^TestPTYProbeChild$", "--", mode)
	cmd.ExtraFiles = extraFiles
	return cmd
}

func TestPTYProbeChild(t *testing.T) {
	if len(os.Args) < 4 || os.Args[len(os.Args)-2] != "--" {
		return
	}
	watchdog := time.AfterFunc(3*ptyProbeTimeout, func() { os.Exit(93) })
	defer watchdog.Stop()

	info, err := os.Stdout.Stat()
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode()&os.ModeCharDevice == 0 {
		t.Fatalf("child stdout is not a terminal device: %v", info.Mode())
	}
	switch mode := os.Args[len(os.Args)-1]; mode {
	case "final":
	case "descendant":
		hold := os.NewFile(3, "hold")
		child := ptyChildCommand(t, "holder", hold)
		child.Stdout = os.Stdout
		child.Stderr = os.Stderr
		child.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
		if err := child.Start(); err != nil {
			t.Fatal(err)
		}
	case "burst":
		writePTYProbeBytes(t, os.Stdout, ptyBurst())
		report := os.NewFile(3, "burst progress")
		writePTYProbeBytes(t, report, []byte{1})
	case "wait", "holder":
		if mode == "wait" {
			writePTYProbeBytes(t, os.Stdout, []byte("ready"))
		}
		hold := os.NewFile(3, "hold")
		var release [1]byte
		if _, err := io.ReadFull(hold, release[:]); err != nil && err != io.EOF {
			t.Fatal(err)
		}
		os.Exit(0)
	default:
		t.Fatalf("unknown PTY probe mode %q", mode)
	}
	writePTYProbeBytes(t, os.Stdout, []byte("stdout: ready\n"))
	writePTYProbeBytes(t, os.Stderr, []byte("stderr: final!"))
	os.Exit(ptyChildExit)
}

func writePTYProbeBytes(t *testing.T, target *os.File, data []byte) {
	t.Helper()
	if n, err := target.Write(data); err != nil || n != len(data) {
		t.Fatalf("write to %s: %d of %d bytes, error = %v", target.Name(), n, len(data), err)
	}
}

func ptyBurst() []byte {
	burst := make([]byte, 1<<20)
	var ordinal [4]byte
	for offset := 0; offset < len(burst); offset += hex.EncodedLen(len(ordinal)) {
		binary.BigEndian.PutUint32(ordinal[:], uint32(offset))
		hex.Encode(burst[offset:], ordinal[:])
	}
	return burst
}
