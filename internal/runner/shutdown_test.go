//go:build darwin || linux

package runner

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/signal"
	"runtime"
	"slices"
	"syscall"
	"testing"
	"time"

	"github.com/creack/pty"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/terminal"
	"golang.org/x/sys/unix"
)

const (
	runnerShutdownReady = "shutdown-ready\r\n"
	runnerShutdownTail  = "term received\r\n\x1b[32mfinal\x1b[0m"
	runnerShutdownCode  = 7
)

func TestLiveRunnerShutdownDrainsTermTailAndRestoresAttachedStreams(t *testing.T) {
	for _, tc := range []struct {
		name      string
		finishErr error
		state     string
		want      []string
	}{
		{name: "complete", state: "complete"},
		{name: "event finalization fails", finishErr: errors.New("fixture event write refused"), state: "incomplete", want: []string{"fixture event write refused"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			outer := runnerShutdownAttach(t)
			if err := outer.terminal.EnterRaw(); err != nil {
				t.Fatal(err)
			}
			native := NewNativeProcessHost()
			spec := runnerProcessTestSpec(t, "shutdown")
			spec.Argv = []string{spec.Argv[0], "-test.run=^TestLiveRunnerShutdownPrivateChild$", "--", "shutdown"}
			identity := runnerProcessTestSpawn(t, native, spec)
			model, err := screen.New(spec.Size.Rows, spec.Size.Cols, nil)
			if err != nil {
				t.Fatal(err)
			}
			transport, err := NewTransport(model, TransportLimits{InputBytes: 4096, DisplayBytes: 4096, BytesPerTick: 4096}, time.Now)
			if err != nil {
				t.Fatal(err)
			}
			observer := &transportTestObserver{}
			input, output, err := outer.terminal.Endpoints()
			if err != nil {
				t.Fatal(err)
			}
			childIO := runnerShutdownPTY{native.Terminal()}
			display := runnerShutdownDisplay{output}
			runnerShutdownAwaitReady(t, transport, input, childIO, display, observer)
			runnerShutdownExpectBytes(t, outer.masterFD, runnerShutdownReady)

			deadlines := lifecycle.NewShutdownDeadlines(time.Now(), time.Second)
			proof, err := transport.QuiesceForInput(input, childIO, display, observer, deadlines.StorageDeadline())
			if err != nil || proof.Proof == nil {
				t.Fatalf("initial programmatic input proof=%+v error=%v", proof, err)
			}
			wantExit := lifecycle.ChildExit{Kind: lifecycle.ChildExitCode, Value: runnerShutdownCode}
			events := &runnerShutdownTestEvents{
				t: t, deadline: deadlines.StorageDeadline(), expected: wantExit, finishErr: tc.finishErr,
				onGate: func() {
					if err := transport.ValidateInputProof(proof.Proof, deadlines.StorageDeadline()); err == nil {
						t.Error("shutdown admitted the previously drained programmatic input proof")
					}
					if alive, err := identity.Matches(); err != nil || !alive {
						t.Errorf("input gate ran after native generation was reaped: matches=%t error=%v", alive, err)
					}
				},
				onFinish: func() {
					if _, _, err := outer.terminal.Endpoints(); err != nil {
						t.Errorf("terminal was restored before event finalization: %v", err)
					}
					if seq := transport.Snapshot().OutputSequence; seq != uint64(len(runnerShutdownReady)+len(runnerShutdownTail)) {
						t.Errorf("event finalization observed %d output bytes before final drain", seq)
					}
				},
			}
			outcome := RunLiveShutdown(native, transport, outer.terminal, observer, events, deadlines, nil)
			if outcome.NativeExit == nil || *outcome.NativeExit != wantExit || outcome.CleanupState != tc.state || !slices.Equal(outcome.Diagnostics, tc.want) {
				t.Fatalf("live shutdown=%+v, want exit %+v state %s diagnostics %v", outcome, wantExit, tc.state, tc.want)
			}
			if !events.gated || !events.finished {
				t.Fatal("live shutdown skipped input gate or event finalization")
			}
			runnerShutdownExpectBytes(t, outer.masterFD, runnerShutdownTail)
			if ready := runnerShutdownPoll(t, outer.masterFD, 0); ready != 0 {
				t.Fatalf("outer display contains extra bytes after shutdown, poll events %d", ready)
			}
			runnerProcessTestReaped(t, identity.PID)
			outer.assertRestored(t)
		})
	}
}

type runnerShutdownTestEvents struct {
	t               *testing.T
	deadline        time.Time
	expected        lifecycle.ChildExit
	finishErr       error
	onGate          func()
	onFinish        func()
	gated, finished bool
}

func (e *runnerShutdownTestEvents) GateShutdown(deadline time.Time) {
	e.t.Helper()
	if e.gated || e.finished || !deadline.Equal(e.deadline) {
		e.t.Fatalf("input gate deadline=%v, want original storage deadline %v", deadline, e.deadline)
	}
	e.gated = true
	e.onGate()
}

func (e *runnerShutdownTestEvents) FinishEventsUntil(deadline time.Time, native *lifecycle.ChildExit) (uint64, uint64, error) {
	e.t.Helper()
	if !e.gated || e.finished || !deadline.Equal(e.deadline) || native == nil || *native != e.expected {
		e.t.Fatalf("event finalization deadline=%v exit=%+v, want original storage deadline %v and exact exit %+v", deadline, native, e.deadline, e.expected)
	}
	e.finished = true
	e.onFinish()
	return 0, 0, e.finishErr
}

type runnerShutdownPTY struct{ *terminal.PTYSession }

func (p runnerShutdownPTY) Read(buf []byte) (int, error)  { return p.TryRead(buf) }
func (p runnerShutdownPTY) Write(buf []byte) (int, error) { return p.TryWrite(buf) }

type runnerShutdownDisplay struct{ io.Writer }

func (runnerShutdownDisplay) Flush() error { return nil }

func runnerShutdownAwaitReady(t *testing.T, transport *Transport, input io.Reader, native runnerShutdownPTY, display runnerShutdownDisplay, observer TransportObserver) {
	t.Helper()
	deadline := time.Now().Add(runnerProcessTestBudget)
	for transport.Snapshot().OutputSequence < uint64(len(runnerShutdownReady)) {
		if !time.Now().Before(deadline) {
			t.Fatal(os.ErrDeadlineExceeded)
		}
		time.Sleep(time.Millisecond)
		if _, err := transport.Tick(input, native, display, observer); err != nil {
			t.Fatal(err)
		}
	}
	if transport.PendingDisplayBytes() != 0 {
		t.Fatal("private ready display remained buffered")
	}
}

type runnerShutdownOuter struct {
	terminal      *terminal.AttachedTerminal
	masterFD      int
	input, output *os.File
	before        [2]int
}

func runnerShutdownAttach(t *testing.T) runnerShutdownOuter {
	t.Helper()
	master, input, err := pty.Open()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { master.Close(); input.Close() })
	if err := pty.Setsize(master, &pty.Winsize{Rows: 32, Cols: 104}); err != nil {
		t.Fatal(err)
	}
	masterFD := int(master.Fd())
	if err := unix.SetNonblock(masterFD, true); err != nil {
		t.Fatal(err)
	}
	output, err := os.OpenFile(input.Name(), os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { output.Close() })
	for _, file := range []*os.File{input, output} {
		raw, err := file.SyscallConn()
		if err != nil {
			t.Fatal(err)
		}
		var flagErr error
		if err := raw.Control(func(fd uintptr) { flagErr = unix.SetNonblock(int(fd), false) }); err != nil || flagErr != nil {
			t.Fatal(errors.Join(err, flagErr))
		}
	}
	outer := runnerShutdownOuter{masterFD: masterFD, input: input, output: output, before: runnerShutdownFlags(t, input, output)}
	if (outer.before[0]|outer.before[1])&unix.O_NONBLOCK != 0 {
		t.Fatalf("private outer descriptors must start blocking: %v", outer.before)
	}
	outer.terminal, err = terminal.NewAttachedTerminal(input)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := outer.terminal.Close(); err != nil {
			t.Error(err)
		}
	})
	if err := outer.terminal.ConfigureNonblocking(output); err != nil {
		t.Fatal(err)
	}
	flags := runnerShutdownFlags(t, input, output)
	want := [2]int{outer.before[0] | unix.O_NONBLOCK, outer.before[1] | unix.O_NONBLOCK}
	if flags != want {
		t.Fatalf("private outer descriptors did not enter nonblocking mode: before=%v after=%v want=%v", outer.before, flags, want)
	}
	return outer
}

func (outer runnerShutdownOuter) assertRestored(t *testing.T) {
	t.Helper()
	if flags := runnerShutdownFlags(t, outer.input, outer.output); flags != outer.before {
		t.Fatalf("restored flags=%v, original flags=%v", flags, outer.before)
	}
	if _, _, err := outer.terminal.Endpoints(); err == nil {
		t.Fatal("shutdown left attached endpoints active")
	}
}

func runnerShutdownFlags(t *testing.T, input, output *os.File) [2]int {
	t.Helper()
	var flags [2]int
	for i, file := range []*os.File{input, output} {
		raw, err := file.SyscallConn()
		if err != nil {
			t.Fatal(err)
		}
		var flagErr error
		if err := raw.Control(func(fd uintptr) { flags[i], flagErr = unix.FcntlInt(fd, unix.F_GETFL, 0) }); err != nil || flagErr != nil {
			t.Fatal(errors.Join(err, flagErr))
		}
		if runtime.GOOS == "darwin" {
			// Darwin sets FWASWRITTEN on output independently of mutable status flags.
			const fwaswritten = 0x10000
			flags[i] &^= fwaswritten
		}
	}
	return flags
}

func runnerShutdownExpectBytes(t *testing.T, masterFD int, want string) {
	t.Helper()
	deadline := time.Now().Add(runnerProcessTestBudget)
	got := make([]byte, len(want))
	for offset := 0; offset < len(got); {
		if !time.Now().Before(deadline) {
			t.Fatalf("outer display read %q, want %q", got[:offset], want)
		}
		if runnerShutdownPoll(t, masterFD, 20)&unix.POLLIN == 0 {
			continue
		}
		n, err := unix.Read(masterFD, got[offset:])
		if errors.Is(err, unix.EAGAIN) || errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil || n == 0 {
			t.Fatalf("read outer display after %q: %v", got[:offset], err)
		}
		offset += n
	}
	if string(got) != want {
		t.Fatalf("display bytes=%q, want %q", got, want)
	}
}

func runnerShutdownPoll(t *testing.T, masterFD, timeout int) int16 {
	t.Helper()
	items := []unix.PollFd{{Fd: int32(masterFD), Events: unix.POLLIN}}
	if _, err := unix.Poll(items, timeout); err != nil && !errors.Is(err, unix.EINTR) {
		t.Fatalf("poll private outer master: %v", err)
	}
	return items[0].Revents
}

func TestLiveRunnerShutdownPrivateChild(t *testing.T) {
	if len(os.Args) < 4 || os.Args[len(os.Args)-2] != "--" || os.Args[len(os.Args)-1] != "shutdown" {
		return
	}
	termination := make(chan os.Signal, 1)
	signal.Notify(termination, syscall.SIGTERM)
	defer signal.Stop(termination)
	fmt.Fprintln(os.Stdout, "shutdown-ready")
	select {
	case <-termination:
		fmt.Fprintln(os.Stdout, "term received")
		fmt.Fprint(os.Stderr, "\x1b[32mfinal\x1b[0m")
		os.Exit(runnerShutdownCode)
	case <-time.After(3 * runnerProcessTestBudget):
		t.Fatal("private child did not observe TERM")
	}
}
