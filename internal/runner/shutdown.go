package runner

import (
	"errors"
	"io"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/terminal"
)

type ShutdownEvents interface {
	GateShutdown(deadline time.Time)
	FinishEventsUntil(deadline time.Time, native *lifecycle.ChildExit) (pending, unsavedGap uint64, err error)
}

func RunLiveShutdown(process *NativeProcessHost, transport *Transport, outer *terminal.AttachedTerminal,
	observer TransportObserver, events ShutdownEvents, deadlines lifecycle.ShutdownDeadlines,
	native *lifecycle.ChildExit) lifecycle.ShutdownOutcome {
	input, output, err := outer.Endpoints()
	host := &liveShutdown{
		process: process, transport: transport, outer: outer, observer: observer,
		events: events, deadlines: deadlines, childExited: native != nil,
		input: input, display: shutdownDisplay{output}, endpointErr: err,
	}
	return lifecycle.Shutdown(host, deadlines, native)
}

type liveShutdown struct {
	process       *NativeProcessHost
	transport     *Transport
	outer         *terminal.AttachedTerminal
	observer      TransportObserver
	events        ShutdownEvents
	deadlines     lifecycle.ShutdownDeadlines
	input         io.Reader
	display       shutdownDisplay
	endpointErr   error
	childExited   bool
	slaveReleased bool
}

type shutdownDisplay struct{ io.Writer }

func (shutdownDisplay) Flush() error { return nil }

type shutdownPTY struct{ *terminal.PTYSession }

func (pty shutdownPTY) Read(p []byte) (int, error)  { return pty.TryRead(p) }
func (pty shutdownPTY) Write(p []byte) (int, error) { return pty.TryWrite(p) }

func (*liveShutdown) Now() time.Time { return time.Now() }

func (host *liveShutdown) GateProgrammaticInput() {
	host.transport.InvalidateInputDrain()
	host.events.GateShutdown(host.deadlines.StorageDeadline())
}

func (host *liveShutdown) TermVerifiedDescendants() error {
	return host.signal(syscall.SIGTERM, host.deadlines.ChildDeadline())
}

func (host *liveShutdown) KillVerifiedSurvivors() error {
	return host.signal(syscall.SIGKILL, host.deadlines.DisplayDeadline())
}

func (host *liveShutdown) signal(signal syscall.Signal, deadline time.Time) error {
	if !host.Now().Before(deadline) {
		return nil
	}
	return host.process.signalVerified(signal, deadline)
}

func (host *liveShutdown) DrainAndReapUntil(deadline time.Time) (*lifecycle.ChildExit, error) {
	pty := host.process.Terminal()
	if pty == nil {
		return host.process.TryWait()
	}
	for host.Now().Before(deadline) {
		exit, err := host.process.TryWait()
		if err != nil {
			return exit, err
		}
		host.childExited = host.childExited || exit != nil
		if !host.childExited && host.endpointErr == nil {
			if err := host.forwardHumanInput(shutdownPTY{pty}, deadline); err != nil {
				return exit, err
			}
		}
		done, progress, err := host.drainChild(pty, deadline)
		if errors.Is(err, errTransportDeadline) {
			break
		}
		if err != nil || done {
			return exit, err
		}
		if !progress {
			waitShutdownPoll(deadline)
		}
	}
	return host.process.TryWait()
}

func (host *liveShutdown) forwardHumanInput(pty shutdownPTY, deadline time.Time) error {
	transport := host.transport
	transport.expireReplyPrefix(transport.now())
	read, err := transport.readOuter(host.input, transport.limits.BytesPerTick)
	transport.retainOuter(read)
	if err != nil {
		return err
	}
	if !host.Now().Before(deadline) {
		return nil
	}
	_, err = transport.forwardInput(pty, transport.limits.BytesPerTick)
	return err
}

func (host *liveShutdown) drainChild(pty *terminal.PTYSession, deadline time.Time) (done, progress bool, err error) {
	transport := host.transport
	if err := transport.checkDeadline(deadline); err != nil {
		return false, false, err
	}
	budget := transport.limits.BytesPerTick
	round, err := transport.serviceChild(shutdownPTY{pty}, host.observer, budget, deadline)
	if err != nil {
		return false, false, err
	}
	quiet := round.read.quiet || transport.childEOF
	if host.childExited && quiet && !host.slaveReleased {
		if err := pty.CloseSlave(); err != nil {
			return false, false, err
		}
		host.slaveReleased = true
	}
	written := 0
	if host.endpointErr == nil {
		if err := transport.checkDeadline(deadline); err != nil {
			return false, false, err
		}
		written, _, err = transport.serviceDisplay(host.display, budget, deadline)
		if err != nil {
			return false, false, err
		}
	}
	if host.childExited && quiet {
		survivors, err := host.process.Survivors()
		if err != nil || !survivors {
			return !survivors, false, err
		}
	}
	return false, round.used > 0 || written > 0, nil
}

func (host *liveShutdown) ClosePTY() error {
	var err error
	if pty := host.process.Terminal(); pty != nil {
		err = pty.Close()
	}
	if host.transport.PendingInputBytes() != 0 {
		err = errors.Join(err, errors.New("human input tail remains undelivered after native termination"))
	}
	return err
}

func (host *liveShutdown) FinalNativeExit() (*lifecycle.ChildExit, error) {
	return host.process.TryWait()
}

func (host *liveShutdown) NativeWasSpawned() bool { return host.process.child != nil }

func (host *liveShutdown) FlushDisplayUntil(deadline time.Time) (uint64, error) {
	transport := host.transport
	flushErr := host.endpointErr
	var observeErr error
	var nativeErr error
	for host.Now().Before(deadline) {
		budget := transport.limits.BytesPerTick
		observed := 0
		if observeErr == nil && !transport.observationComplete() {
			observed, observeErr = transport.observePending(host.observer, budget, deadline)
		}
		written := 0
		if flushErr == nil && host.Now().Before(deadline) {
			written, _, flushErr = transport.serviceDisplay(host.display, budget, deadline)
		}
		reaped := host.childExited || !host.NativeWasSpawned()
		var survivors bool
		if nativeErr == nil {
			var exit *lifecycle.ChildExit
			exit, nativeErr = host.process.TryWait()
			host.childExited = host.childExited || exit != nil
			reaped = reaped || host.childExited
			if nativeErr == nil && reaped {
				survivors, nativeErr = host.process.Survivors()
			}
		}
		if (nativeErr != nil || reaped && !survivors) &&
			(flushErr != nil || transport.PendingDisplayBytes() == 0) &&
			(observeErr != nil || transport.observationComplete()) {
			break
		}
		if written == 0 && observed == 0 {
			waitShutdownPoll(deadline)
		}
	}
	dropped := uint64(transport.PendingDisplayBytes())
	transport.display = nil
	survivors, err := host.process.Survivors()
	if err == nil && survivors {
		err = errors.New("owned descendants remain unconfirmed")
	}
	if errors.Is(flushErr, errTransportDeadline) {
		flushErr = nil
	}
	return dropped, errors.Join(flushErr, observeErr, nativeErr, err)
}

func (host *liveShutdown) FinishEventsUntil(deadline time.Time, native *lifecycle.ChildExit) (uint64, uint64, error) {
	return host.events.FinishEventsUntil(deadline, native)
}

func (host *liveShutdown) RestoreTerminal() error { return host.outer.Restore() }

func waitShutdownPoll(deadline time.Time) {
	time.Sleep(min(5*time.Millisecond, time.Until(deadline)))
}
