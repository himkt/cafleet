//go:build darwin || linux

package runner

import (
	"context"
	"errors"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/lookup"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/himkt/cafleet/internal/terminal"
	"github.com/ncruces/go-sqlite3"
)

type memberService struct {
	ctx         context.Context
	conn        *sqlite3.Conn
	outer       *terminal.AttachedTerminal
	handshake   *Handshake
	process     *NativeProcessHost
	run         broker.RunRecord
	placement   broker.Placement
	databaseURL string
	reader      io.Reader
	display     TransportDisplay
	transport   *Transport
	events      *serviceEvents
	input       *serviceInput
	control     *runningControlPump
	turns       *InputTurns
	lookup      *lookup.Lookup
	runner      host.ProcessIdentity
	child       host.ProcessIdentity
	resize      <-chan os.Signal
	nativeExit  *lifecycle.ChildExit
	shutdown    *lifecycle.ShutdownDeadlines
}

// RunMember runs one registered native member and returns its numeric exit status.
func RunMember(ctx context.Context, conn *sqlite3.Conn, descriptorPath string, outer *terminal.AttachedTerminal) (int, error) {
	return runMemberWith(ctx, conn, descriptorPath, outer, validateMemberSpawn)
}

func runMemberWith(ctx context.Context, conn *sqlite3.Conn, descriptorPath string, outer *terminal.AttachedTerminal,
	validateSpawn func(broker.RunRecord, artifact.SpawnSpec) error) (code int, err error) {
	defer func() { err = errors.Join(err, outer.Restore()) }()
	reader, output, err := outer.Endpoints()
	if err != nil {
		return 1, err
	}
	ctx, stop := signal.NotifyContext(ctx, syscall.SIGHUP, syscall.SIGTERM, os.Interrupt)
	defer stop()
	resize := make(chan os.Signal, 1)
	signal.Notify(resize, syscall.SIGWINCH)
	defer signal.Stop(resize)
	if err := ctx.Err(); err != nil {
		return 1, err
	}
	lookupHost, lookupEnvironment := lookup.Prepare()
	defer func() { err = errors.Join(err, lookupHost.Close()) }()
	service := &memberService{
		ctx: ctx, conn: conn, outer: outer, process: NewNativeProcessHost(), lookup: lookupHost,
		reader: reader, display: shutdownDisplay{output}, resize: resize,
	}
	startup := &memberHandshakeHost{
		service: service, validateSpawn: validateSpawn, lookupEnvironment: lookupEnvironment,
	}
	service.handshake, err = NewHandshake(conn, descriptorPath, startup)
	if err != nil {
		return 1, err
	}
	defer func() { err = errors.Join(err, service.handshake.Close()) }()
	service.run = service.handshake.run
	service.databaseURL = "sqlite:///" + service.run.DatabaseIdentity.CanonicalPath()
	service.events, err = newServiceEvents(service.run, service.handshake.deadline)
	if err != nil {
		return 1, err
	}
	defer func() { err = errors.Join(err, service.events.Close()) }()
	started, err := service.handshake.WaitStart(ctx)
	if err != nil {
		return 1, errors.Join(err, service.compensateStartup())
	}
	service.run = service.handshake.run
	service.runner, service.child = started.Runner, started.Child
	if err := service.events.Started(service.run); err != nil {
		return 1, errors.Join(err, service.compensateStartup())
	}
	err = storage.WithBudget(conn, service.handshake.deadline, func() error {
		return service.initRunning(started, startup.size)
	})
	if err != nil {
		return 1, errors.Join(err, service.compensateStartup())
	}
	defer func() { err = errors.Join(err, service.control.Close()) }()
	loopErr := service.runTurns()
	outcome, cleanupErr := service.finishRunning()
	status, statusErr := lifecycle.RunnerExitStatus(outcome.NativeExit, outcome.CleanupState == "complete")
	return int(status), errors.Join(loopErr, cleanupErr, statusErr)
}

func validateMemberSpawn(run broker.RunRecord, spec artifact.SpawnSpec) error {
	agent, ok := backend.Lookup(run.Backend)
	if !ok {
		return errors.New("native spawn backend unavailable")
	}
	policy, err := agent.ResolvePolicy(run.RequestedMode)
	if err != nil {
		return err
	}
	if policy.ResolvedMode != run.ResolvedMode {
		return errors.New("native spawn permission mode does not match the registered policy")
	}
	if len(spec.Argv) == 0 || !filepath.IsAbs(spec.Argv[0]) {
		return errors.New("absolute native executable required")
	}
	_, err = agent.SpawnPermissionArgv(spec.Argv, policy)
	return err
}

type memberHandshakeHost struct {
	service           *memberService
	validateSpawn     func(broker.RunRecord, artifact.SpawnSpec) error
	lookupEnvironment []string
	size              terminal.Size
}

func (*memberHandshakeHost) Now() time.Time { return time.Now() }

func (h *memberHandshakeHost) WallStamp() string { return previewStamp(h.Now()) }

func (*memberHandshakeHost) RunnerIdentity() (host.ProcessIdentity, error) {
	info, err := host.InspectProcess(os.Getpid())
	if err != nil {
		return host.ProcessIdentity{}, err
	}
	if info == nil || info.Zombie {
		return host.ProcessIdentity{}, errors.New("runner process generation is unavailable")
	}
	return info.Identity, nil
}

func (*memberHandshakeHost) CreatorMatches(creator host.ProcessIdentity) (bool, error) {
	info, err := host.InspectProcess(creator.PID)
	return info != nil && !info.Zombie && info.Identity == creator, err
}

func (h *memberHandshakeHost) ValidateSpawn(run broker.RunRecord, spec artifact.SpawnSpec) error {
	return h.validateSpawn(run, spec)
}

func (h *memberHandshakeHost) Spawn(spec artifact.SpawnSpec, deadline time.Time) (host.ProcessIdentity, error) {
	service := h.service
	if err := service.ctx.Err(); err != nil {
		return host.ProcessIdentity{}, err
	}
	size, err := service.outer.Size()
	if err != nil {
		return host.ProcessIdentity{}, err
	}
	h.size = size
	if err := service.outer.EnterRaw(); err != nil {
		return host.ProcessIdentity{}, err
	}
	spec.Size = artifact.TerminalSize{Rows: size.Rows, Cols: size.Cols}
	spec.Environment = slices.Clone(spec.Environment)
	for _, entry := range h.lookupEnvironment {
		name, value, ok := strings.Cut(entry, "=")
		if !ok {
			return host.ProcessIdentity{}, errors.New("invalid lookup environment assignment")
		}
		spec.Environment = append(spec.Environment, [2]string{name, value})
	}
	child, err := service.process.Spawn(spec, deadline)
	if err != nil {
		return child, err
	}
	if version := service.run.NativeVersion; version != nil {
		service.lookup.Bind(service.run.Backend, *version, child)
	}
	return child, nil
}

func (s *memberService) initRunning(started control.StartedReply, size terminal.Size) error {
	current, err := broker.ValidateOwner(s.conn, s.run.Owner())
	if err != nil {
		return err
	}
	if !started.Identity.Same(artifact.ControlIdentityFromRun(current)) || current.Status != "running" ||
		current.ChildPID == nil || *current.ChildPID != int64(started.Child.PID) ||
		current.ChildStartIdentity == nil || *current.ChildStartIdentity != started.Child.StartIdentity {
		return errors.New("running service requires the committed startup child")
	}
	member, err := broker.GetMember(s.conn, current.MemberID, current.FleetID)
	if err != nil {
		return err
	}
	if member == nil || member.Placement.MuxPaneID == nil {
		return errors.New("running member has no registered pane")
	}
	s.run, s.placement = current, member.Placement
	model, err := screen.New(size.Rows, size.Cols, nil)
	if err != nil {
		return err
	}
	s.transport, err = NewTransport(model, TransportLimits{InputBytes: 65536, DisplayBytes: 262144, BytesPerTick: 16384}, time.Now)
	if err != nil {
		return err
	}
	s.transport.SetLookup(s.lookup)
	s.turns = NewInputTurns()
	s.input, err = newServiceInput(s)
	if err != nil {
		return err
	}
	s.events.enqueueStoppedResults = s.enqueueStoppedResults
	s.control, err = s.handshake.takeRunningControl()
	return err
}

func (s *memberService) runTurns() error {
	timer := time.NewTimer(time.Hour)
	timer.Stop()
	defer timer.Stop()
	for s.shutdown == nil && s.ctx.Err() == nil {
		progress, outcome, err := s.turns.RunTurn(s)
		if errors.Is(err, context.Canceled) && s.ctx.Err() != nil {
			return nil
		}
		if err != nil {
			return err
		}
		if outcome.Shutdown != nil {
			if s.shutdown == nil {
				s.shutdown = outcome.Shutdown
			}
			return nil
		}
		if outcome.ClientID != 0 {
			if err := s.control.ReplyInput(outcome.ClientID, outcome.Reply, outcome.ReplyError); err != nil {
				return err
			}
		}
		if s.input.takeResize() {
			size, err := s.outer.Size()
			if err != nil {
				return err
			}
			if err := s.transport.Resize(s.process.Terminal(), size.Rows, size.Cols); err != nil {
				return err
			}
		}
		if wait := RunnerTickSleep(progress, s.events.NextDeadline(), time.Now()); wait > 0 {
			timer.Reset(wait)
			select {
			case <-s.ctx.Done():
				return nil
			case <-timer.C:
			}
		}
	}
	return nil
}

func (s *memberService) selectShutdown(start time.Time) lifecycle.ShutdownDeadlines {
	if s.shutdown == nil {
		deadlines := lifecycle.NewShutdownDeadlines(start, time.Second)
		s.shutdown = &deadlines
	}
	return *s.shutdown
}

func (s *memberService) compensateStartup() error {
	deadlines := s.selectShutdown(time.Now())
	s.lookup.Cancel()
	outcome := s.process.Terminate(deadlines)
	if s.handshake.run.Status == "running" && s.run.Status != "running" {
		if err := s.events.Started(s.handshake.run); err != nil {
			outcome.Fail(err.Error())
		}
	}
	s.events.GateShutdown(deadlines.StorageDeadline())
	_, _, eventsErr := s.events.FinishEventsUntil(deadlines.StorageDeadline(), outcome.NativeExit)
	if eventsErr != nil {
		outcome.Fail(eventsErr.Error())
	}
	recordErr := s.events.RecordCleanup(outcome, deadlines.StorageDeadline(), s.handshake.runLock, nil)
	if len(outcome.Diagnostics) != 0 {
		return errors.Join(errors.New(strings.Join(outcome.Diagnostics, "; ")), recordErr)
	}
	return recordErr
}

func (s *memberService) finishRunning() (lifecycle.ShutdownOutcome, error) {
	deadlines := s.selectShutdown(time.Now())
	s.input.gateShutdown(deadlines.StorageDeadline())
	outcome := RunLiveShutdown(s.process, s.transport, s.outer, s.events, s.events, deadlines, s.nativeExit)
	preview := &servicePreviewRetirement{
		run: s.run, placement: s.placement, attempt: s.input.preview.RetirementEvidence(),
	}
	recordErr := s.events.RecordCleanup(outcome, deadlines.StorageDeadline(), s.handshake.runLock, preview)
	if recordErr != nil {
		outcome.Fail("cleanup evidence pending: " + recordErr.Error())
	}
	reply := control.ShutdownReply{CleanupState: outcome.CleanupState, Diagnostics: outcome.Diagnostics}
	if exit := outcome.NativeExit; exit != nil {
		kind := "Code"
		if exit.Kind == lifecycle.ChildExitSignal {
			kind = "Signal"
		}
		reply.NativeExit = &control.LifecycleExit{Kind: kind, Value: exit.Value}
	}
	replyErr := s.control.ReplyShutdown(context.WithoutCancel(s.ctx), reply, nil, deadlines.StorageDeadline())
	return outcome, errors.Join(recordErr, replyErr)
}
