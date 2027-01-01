//go:build darwin || linux

package director

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"slices"
	"sync"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/lookup"
	"github.com/himkt/cafleet/internal/runner"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/himkt/cafleet/internal/terminal"
)

type RelayTransportOptions struct {
	Input, Output     *os.File
	Diagnostics       io.Writer
	Native            *exec.Cmd
	AttachmentRoot    string
	ResolveAttachment func(context.Context, host.ProcessIdentity, []string, string, storage.Identity) (*RelayAttachment, error)
}

const relayPollInterval = 2 * time.Millisecond

type nativeRelayHost struct {
	ctx               context.Context
	cancel            context.CancelFunc
	options           RelayTransportOptions
	outer             *terminal.AttachedTerminal
	input             io.Reader
	display           relayDisplay
	native            *terminal.PTYSession
	transport         *runner.Transport
	lookup            *lookup.Lookup
	child             host.ProcessIdentity
	resize            chan os.Signal
	attachments       chan relayRequest
	workerDone        chan struct{}
	childDone         chan struct{}
	clock             *time.Ticker
	exit              *lifecycle.ChildExit
	waitErr           error
	proof             *runner.DrainedInput
	generation        uint64
	size              terminal.Size
	manualSubmitReady bool
	diagnostics       sync.Mutex
}

type relayRequest struct {
	ctx      context.Context
	agent    string
	database storage.Identity
	result   chan error
}

type relayDisplay struct{ io.Writer }

func (display relayDisplay) Write(bytes []byte) (int, error) {
	count, err := display.Writer.Write(bytes)
	if count > 0 && errors.Is(err, io.ErrShortWrite) {
		err = nil
	}
	return count, err
}

func (relayDisplay) Flush() error { return nil }

type relayPTY struct{ *terminal.PTYSession }

func (pty relayPTY) Read(bytes []byte) (int, error)  { return pty.TryRead(bytes) }
func (pty relayPTY) Write(bytes []byte) (int, error) { return pty.TryWrite(bytes) }

type relayObserver struct{}

func (relayObserver) Observe(runner.TransportSnapshot) error { return nil }
func (relayObserver) InputHealth() control.ObservationHealth { return control.ObservationHealth{} }

func RunRelayTransport(ctx context.Context, options RelayTransportOptions) (_ int, err error) {
	if options.Native == nil || options.Native.Process != nil || !terminal.IsTerminal(options.Input) || !terminal.IsTerminal(options.Output) {
		return 1, errors.New("Director relay requires a caller terminal and an unstarted native command")
	}
	if err := ctx.Err(); err != nil {
		return 1, err
	}
	if options.AttachmentRoot == "" {
		options.AttachmentRoot = attachmentRoot
	}
	outer, err := terminal.NewAttachedTerminal(options.Input)
	if err != nil {
		return 1, err
	}
	defer func() { err = errors.Join(err, outer.Close()) }()
	size, err := outer.Size()
	if err != nil {
		return 1, err
	}
	native, err := terminal.PreparePTY(size.Rows, size.Cols)
	if err != nil {
		return 1, err
	}
	defer func() { err = errors.Join(err, native.Close()) }()
	model, err := screen.New(size.Rows, size.Cols, nil)
	if err != nil {
		return 1, err
	}
	transport, err := runner.NewTransport(model, runner.TransportLimits{
		InputBytes: 64 * 1024, DisplayBytes: 256 * 1024, BytesPerTick: 16 * 1024,
	}, time.Now)
	if err != nil {
		return 1, err
	}
	if err := outer.ConfigureNonblocking(options.Output); err != nil {
		return 1, err
	}
	input, output, err := outer.Endpoints()
	if err != nil {
		return 1, err
	}
	if err := outer.EnterRaw(); err != nil {
		return 1, err
	}
	wake, resize := make(chan os.Signal, 1), make(chan os.Signal, 1)
	signal.Notify(wake, syscall.SIGURG)
	signal.Notify(resize, syscall.SIGWINCH)
	signals, stopSignals := signal.NotifyContext(ctx, syscall.SIGHUP, syscall.SIGINT, syscall.SIGTERM, syscall.SIGQUIT)
	defer stopSignals()
	ctx, cancel := context.WithCancel(signals)
	defer cancel()
	defer signal.Stop(wake)
	defer signal.Stop(resize)
	lookupHost, environment := lookup.Prepare()
	defer func() { err = errors.Join(err, lookupHost.Close()) }()
	if lookupHost != nil {
		transport.SetLookup(lookupHost)
	}
	if len(environment) != 0 {
		options.Native.Env = append(options.Native.Environ(), environment...)
	}
	if err := native.Start(options.Native); err != nil {
		return 1, err
	}
	relay := &nativeRelayHost{
		ctx: ctx, cancel: cancel, options: options, outer: outer, input: input, display: relayDisplay{output},
		native: native, transport: transport, lookup: lookupHost, resize: resize,
		childDone: make(chan struct{}), workerDone: make(chan struct{}), attachments: make(chan relayRequest),
		clock: time.NewTicker(relayPollInterval),
	}
	info, inspectErr := host.InspectProcessState(options.Native.Process.Pid)
	if inspectErr == nil && relayOwnsChild(info) {
		relay.child = info.Identity
	}
	go relay.waitChild()
	go relay.receiveAttachments(wake)
	return RunRelay(relay)
}

func (relay *nativeRelayHost) waitChild() {
	defer close(relay.childDone)
	if err := relay.options.Native.Wait(); err != nil {
		var exitError *exec.ExitError
		if !errors.As(err, &exitError) {
			relay.waitErr = err
			return
		}
	}
	status, ok := relay.options.Native.ProcessState.Sys().(syscall.WaitStatus)
	switch {
	case ok && status.Exited():
		relay.exit = &lifecycle.ChildExit{Kind: lifecycle.ChildExitCode, Value: int32(status.ExitStatus())}
	case ok && status.Signaled():
		relay.exit = &lifecycle.ChildExit{Kind: lifecycle.ChildExitSignal, Value: int32(status.Signal())}
	default:
		relay.waitErr = errors.New("native Director returned an unknown exit status")
	}
}

func (relay *nativeRelayHost) receiveAttachments(wake <-chan os.Signal) {
	defer close(relay.workerDone)
	for {
		select {
		case <-relay.ctx.Done():
			return
		case <-wake:
			ctx, cancel := context.WithTimeout(relay.ctx, attachmentRequestBudget)
			_, err := receiveBoundedRequest(ctx, relay.options.AttachmentRoot, attachmentReceiveBudget, func(agent string, database storage.Identity) error {
				request := relayRequest{ctx: ctx, agent: agent, database: database, result: make(chan error, 1)}
				select {
				case <-ctx.Done():
					return ctx.Err()
				case relay.attachments <- request:
				}
				select {
				case err := <-request.result:
					return err
				case <-ctx.Done():
					return ctx.Err()
				}
			})
			cancel()
			if err != nil && relay.ctx.Err() == nil {
				relay.Diagnostic("PTY request failed: " + err.Error())
			}
		}
	}
}

func (relay *nativeRelayHost) verifyChild() error {
	if relay.child.PID != 0 {
		info, err := host.InspectProcessState(relay.child.PID)
		if err != nil {
			return err
		}
		if relayOwnsChild(info) && info.Identity == relay.child {
			return nil
		}
	}
	return errors.New("native Director generation is unavailable")
}

func relayOwnsChild(info *host.ProcessInfo) bool {
	return info != nil && !info.Zombie && info.Identity.StartIdentity != "" &&
		info.ParentPID == os.Getpid() && info.ProcessGroupID == info.Identity.PID
}

func (relay *nativeRelayHost) resolve(request relayRequest) (*RelayAttachment, error) {
	if err := request.ctx.Err(); err != nil {
		return nil, err
	}
	if relay.options.ResolveAttachment == nil {
		return nil, errors.New("Director attachment resolver is unavailable")
	}
	if err := relay.verifyChild(); err != nil {
		return nil, err
	}
	attachment, err := relay.options.ResolveAttachment(request.ctx, relay.child, slices.Clone(relay.options.Native.Args), request.agent, request.database)
	if err == nil {
		err = relay.verifyChild()
	}
	if err == nil && (attachment == nil || attachment.Agent != request.agent || attachment.Native != relay.child || !attachment.Database.Same(request.database)) {
		err = errors.New("Director attachment authority changed during resolution")
	}
	if err != nil {
		return nil, refuseRelayAttachment(attachment, err)
	}
	complete := attachment.Complete
	attachment.Complete = func(err error) {
		request.result <- err
		if complete != nil {
			complete(err)
		}
	}
	attachment.Lookup = relay.lookup
	attachment.requestDeadline, _ = request.ctx.Deadline()
	return attachment, nil
}

func refuseRelayAttachment(attachment *RelayAttachment, err error) error {
	if attachment != nil {
		if attachment.Close != nil {
			err = errors.Join(err, attachment.Close())
		}
		if attachment.Complete != nil {
			attachment.Complete(err)
		}
	}
	return err
}

func (relay *nativeRelayHost) Next() (RelayTick, error) {
	var tick RelayTick
	select {
	case <-relay.childDone:
	case <-relay.ctx.Done():
	case <-relay.clock.C:
	case request := <-relay.attachments:
		attachment, err := relay.resolve(request)
		if err != nil {
			relay.Diagnostic("PTY request failed: " + err.Error())
			request.result <- err
		}
		tick.Attachment = attachment
	}
	tick.Now = time.Now()
	select {
	case <-relay.childDone:
		tick.NativeExit = relay.exit
		return tick, relay.waitErr
	default:
	}
	tick.Terminating = relay.ctx.Err() != nil
	if tick.Terminating {
		return tick, nil
	}
	select {
	case <-relay.resize:
	default:
	}
	size, err := relay.outer.Size()
	if err != nil {
		return tick, err
	}
	previousResize := relay.transport.ResizeGeneration()
	if err := relay.transport.Resize(relay.native, size.Rows, size.Cols); err != nil {
		return tick, err
	}
	tick.ResizePending = previousResize != relay.transport.ResizeGeneration()
	relay.size = size
	pty := relayPTY{relay.native}
	progress, err := relay.transport.Tick(relay.input, pty, relay.display, relayObserver{})
	tick.ChildEOF, tick.OuterEOF = progress.ChildEOF, progress.OuterEOF
	if err != nil || tick.ChildEOF || tick.OuterEOF {
		if tick.ChildEOF {
			relay.waitAfterChildEOF()
		}
		select {
		case <-relay.childDone:
			tick.Now = time.Now()
			tick.NativeExit = relay.exit
			err = errors.Join(err, relay.waitErr)
		default:
		}
		return tick, err
	}
	err = relay.observeInput(&tick)
	return tick, err
}

func (relay *nativeRelayHost) waitAfterChildEOF() {
	timer := time.NewTimer(relayDrainBudget)
	defer timer.Stop()
	select {
	case <-relay.childDone:
	case <-relay.ctx.Done():
	case <-timer.C:
	}
}

func (relay *nativeRelayHost) observeInput(tick *RelayTick) error {
	relay.proof = nil
	drain, err := relay.transport.QuiesceForInput(relay.input, relayPTY{relay.native}, relay.display, relayObserver{}, tick.Now.Add(relayTurnBudget))
	if err != nil && !runner.IsTransportDeadline(err) {
		return err
	}
	if err == nil {
		relay.proof = drain.Proof
	}
	if relay.proof == nil {
		relay.transport.InvalidatePreviewChat()
	}
	generation := relay.transport.EditorInputGeneration()
	tick.EditorInput, relay.generation = generation != relay.generation, generation
	snapshot := relay.transport.Snapshot()
	tick.Observation = &RelayObservation{
		View:     detector.View{Screen: snapshot.Screen, PaintedCols: relay.size.Cols, CursorKnown: true, AlternateScreenKnown: true},
		Sequence: snapshot.OutputSequence, BracketedPaste: snapshot.Screen.BracketedPaste,
		Current: relay.proof != nil && snapshot.OutputSequence != 0 && relay.transport.PreviewScreenCurrent(),
	}
	return nil
}

func (relay *nativeRelayHost) WriteChild(bytes []byte) (int, error) {
	return relay.writePreview(bytes, time.Now().Add(relayTurnBudget))
}

func (relay *nativeRelayHost) configureManualSubmit(key []byte) error {
	if relay.manualSubmitReady {
		return nil
	}
	if err := relay.transport.SetManualSubmitKey(key); err != nil {
		return err
	}
	relay.manualSubmitReady = true
	return nil
}

func (relay *nativeRelayHost) writePreview(bytes []byte, deadline time.Time) (int, error) {
	if !relay.previewBoundary() || relay.transport.ValidateInputProof(relay.proof, deadline) != nil {
		return 0, runner.ErrPreviewNotAttempted
	}
	for _, poll := range []func(time.Time) (string, error){
		func(deadline time.Time) (string, error) {
			return relay.transport.PollPreviewOuter(relay.input, deadline)
		},
		func(deadline time.Time) (string, error) {
			return relay.transport.PollPreviewChild(relayPTY{relay.native}, deadline)
		},
	} {
		if state, err := poll(deadline); err != nil || state != "quiet" {
			return 0, runner.ErrPreviewNotAttempted
		}
	}
	if !relay.previewBoundary() || relay.transport.ConsumeInputProof(relay.proof, deadline) != nil {
		return 0, runner.ErrPreviewNotAttempted
	}
	return relay.native.TryWrite(bytes)
}

func (relay *nativeRelayHost) previewBoundary() bool {
	if relay.ctx.Err() != nil {
		return false
	}
	select {
	case <-relay.childDone:
		return false
	case <-relay.resize:
		return false
	default:
	}
	size, err := relay.outer.Size()
	return err == nil && size == relay.size
}

func (relay *nativeRelayHost) preparePasteCleanup(deadline time.Time) (runner.PreviewWriter, error) {
	if !relay.previewBoundary() {
		return nil, runner.ErrPreviewNotAttempted
	}
	drain, err := relay.transport.QuiesceForPreviewContinuation(relay.input, relayPTY{relay.native}, relay.display, relayObserver{}, deadline)
	if err != nil {
		return nil, err
	}
	if drain.Proof == nil || relay.transport.EditorInputGeneration() != relay.generation || !relay.previewBoundary() {
		return nil, runner.ErrPreviewNotAttempted
	}
	relay.proof = drain.Proof
	return relay.writePreview, nil
}

type relayTail struct {
	relayPTY
	quiet bool
}

func (tail *relayTail) Read(bytes []byte) (int, error) {
	count, err := tail.TryRead(bytes)
	tail.quiet = count == 0 && errors.Is(err, syscall.EAGAIN)
	return count, err
}

func (relay *nativeRelayHost) DrainAfterExit(deadline time.Time) error {
	tail := &relayTail{relayPTY: relayPTY{relay.native}}
	for time.Now().Before(deadline) {
		tail.quiet = false
		done, err := relay.transport.DrainExitedChild(tail, relay.display)
		if done || err != nil {
			return err
		}
		if tail.quiet {
			if err := relay.native.CloseSlave(); err != nil {
				return err
			}
		}
		time.Sleep(min(relayPollInterval, time.Until(deadline)))
	}
	return nil
}

func (relay *nativeRelayHost) Shutdown() error {
	relay.cancel()
	relay.clock.Stop()
	deadline := time.NewTimer(relayDrainBudget)
	defer deadline.Stop()
	var err error
	select {
	case <-relay.childDone:
	default:
		err = relay.options.Native.Process.Kill()
		if errors.Is(err, os.ErrProcessDone) {
			err = nil
		}
	}
	select {
	case <-relay.childDone:
	case <-deadline.C:
		return errors.Join(err, errors.New("native Director exit remains unconfirmed"))
	}
	select {
	case <-relay.workerDone:
	case <-deadline.C:
		err = errors.Join(err, errors.New("Director attachment worker exceeded its shutdown deadline"))
	}
	return err
}

func (relay *nativeRelayHost) RestoreTerminal() error { return relay.outer.Restore() }

func (relay *nativeRelayHost) Diagnostic(message string) {
	if relay.options.Diagnostics != nil {
		relay.diagnostics.Lock()
		defer relay.diagnostics.Unlock()
		_, _ = fmt.Fprintln(relay.options.Diagnostics, message)
	}
}
