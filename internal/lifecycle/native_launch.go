package lifecycle

import (
	"bytes"
	"errors"
	"fmt"
	"math"
	"os"
	"strings"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
)

type NativeLaunchHost struct {
	server    mux.CallerServer
	runner    mux.CommandRunner
	target    mux.PaneTarget
	cwd       string
	client    *control.Client
	prepared  Prepared
	matches   func(host.ProcessIdentity) (bool, error)
	terminate func(host.ProcessIdentity) error
}

var _ LaunchHost = (*NativeLaunchHost)(nil)

func NewNativeLaunchHost(server mux.CallerServer, runner mux.CommandRunner, target mux.PaneTarget, cwd string) *NativeLaunchHost {
	return newNativeLaunchHostWithProcess(server, runner, target, cwd, host.ProcessIdentity.Matches, terminateLaunchRunner)
}

func newNativeLaunchHostWithProcess(server mux.CallerServer, runner mux.CommandRunner, target mux.PaneTarget, cwd string,
	matches func(host.ProcessIdentity) (bool, error), terminate func(host.ProcessIdentity) error) *NativeLaunchHost {
	return &NativeLaunchHost{server: server, runner: runner, target: target, cwd: cwd, matches: matches, terminate: terminate}
}

func (*NativeLaunchHost) Now() time.Time { return time.Now() }

func (h *NativeLaunchHost) WallStamp() string {
	return h.Now().UTC().Format("2006-01-02T15:04:05.000000+00:00")
}

func (*NativeLaunchHost) CurrentExecutable() (string, error) { return os.Executable() }

func (h *NativeLaunchHost) Close() error {
	if h.client == nil {
		return nil
	}
	client := h.client
	h.client, h.prepared = nil, Prepared{}
	return client.Close()
}

func (h *NativeLaunchHost) boundedMux(deadline time.Time) (Multiplexer, error) {
	runner := mux.WithDeadline(h.runner, deadline, h.Now)
	switch h.server.Backend {
	case "tmux":
		return mux.NewTmux(runner, h.server.Name), nil
	case "herdr":
		return mux.NewHerdr(runner, h.server.Name), nil
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", h.server.Backend)
	}
}

func (h *NativeLaunchHost) SplitRunner(paneName string, argv []string, deadline time.Time) (mux.SpawnedPane, error) {
	adapter, err := h.boundedMux(deadline)
	if err != nil {
		return mux.SpawnedPane{}, fmt.Errorf("runner pane spawn failed: %w", err)
	}
	pane, err := adapter.SpawnMemberPane(h.target, paneName, h.cwd, argv)
	if err != nil {
		return mux.SpawnedPane{}, fmt.Errorf("runner pane spawn failed: %w", err)
	}
	return pane, nil
}

func (h *NativeLaunchHost) ClosePane(pane mux.SpawnedPane, deadline time.Time) error {
	var session string
	switch target := h.target.(type) {
	case mux.NewWindowTarget:
		session = target.Session
	case mux.ColumnTarget:
		session = target.Session
	default:
		return errors.New("runner pane cleanup failed: launch target has no session")
	}
	adapter, err := h.boundedMux(deadline)
	if err != nil {
		return fmt.Errorf("runner pane cleanup failed: %w", err)
	}
	if err := mux.CloseOwnedPane(adapter, mux.PaneContext{Session: session, WindowID: pane.WindowID, PaneID: pane.PaneID}); err != nil {
		return fmt.Errorf("runner pane cleanup failed: %w", err)
	}
	return nil
}

func (h *NativeLaunchHost) RestoreLayoutAfterClose(pane mux.SpawnedPane, deadline time.Time) error {
	adapter, err := h.boundedMux(deadline)
	if err != nil {
		return err
	}
	switch target := h.target.(type) {
	case mux.NewWindowTarget:
		return adapter.RestoreAfterClose(pane.WindowID, nil, nil)
	case mux.ColumnTarget:
		if len(target.ManagedPanes) == 0 {
			return errors.New("a split requires a surviving managed pane")
		}
		anchor := mux.PaneContext{Session: target.Session, WindowID: pane.WindowID, PaneID: target.ManagedPanes[0]}
		if err := mux.RequirePaneContext(adapter, anchor); err != nil {
			return err
		}
		return adapter.RestoreAfterClose(pane.WindowID, target.ManagedPanes, target.DirectorPane)
	default:
		return errors.New("layout restoration requires a launch target")
	}
}

func (h *NativeLaunchHost) WaitPrepared(descriptor artifact.LaunchDescriptor, deadline time.Time) (Prepared, error) {
	if h.client != nil {
		return Prepared{}, errors.New("prepared control connection already exists")
	}
	identity, err := storage.DecodeIdentity(string(descriptor.Identity.DatabaseIdentityJSON))
	if err != nil {
		return Prepared{}, err
	}
	paths, err := artifact.ForRun(identity, descriptor.Identity.RunID)
	if err != nil {
		return Prepared{}, err
	}
	client, err := control.ConnectStarting(paths.ControlSocket, deadline)
	if err != nil {
		return Prepared{}, err
	}
	remaining := min(max(deadline.Sub(h.Now()).Milliseconds(), 0), 10_000)
	reply, err := client.Prepare(descriptor.Identity, uint64(remaining), deadline)
	if err != nil {
		return Prepared{}, errors.Join(err, client.Close())
	}
	prepared := Prepared{Identity: reply.Identity, Runner: reply.Runner}
	h.client, h.prepared = client, prepared
	h.prepared.Identity.DatabaseIdentityJSON = bytes.Clone(prepared.Identity.DatabaseIdentityJSON)
	return prepared, nil
}

func (h *NativeLaunchHost) Start(prepared Prepared, placement broker.Placement, deadline time.Time) (Started, error) {
	if h.client == nil {
		return Started{}, errors.New("prepared control connection required")
	}
	if !h.prepared.Identity.Same(prepared.Identity) || h.prepared.Runner != prepared.Runner {
		return Started{}, errors.New("prepared control identity mismatch")
	}
	if placement.MuxPaneID == nil || strings.TrimSpace(*placement.MuxPaneID) == "" {
		return Started{}, errors.New("published placement requires a concrete pane ID")
	}
	reply, err := h.client.Start(h.prepared.Identity, *placement.MuxPaneID, deadline)
	if err != nil {
		return Started{}, err
	}
	return Started{Identity: reply.Identity, Runner: reply.Runner, Child: reply.Child}, nil
}

func (h *NativeLaunchHost) ShutdownOwned(run broker.RunRecord, deadlines ShutdownDeadlines) (ShutdownOutcome, error) {
	deadline := deadlines.StorageDeadline()
	reply, err := shutdownLaunchControl(run, deadline)
	if err == nil {
		return launchShutdownOutcome(reply)
	}
	if errors.Is(err, control.ErrShutdownReply) {
		return ShutdownOutcome{}, err
	}
	if run.OwnerKind != "runner" || run.OwnerPID <= 0 || run.OwnerPID > math.MaxInt32 ||
		strings.TrimSpace(run.OwnerStartIdentity) == "" {
		return ShutdownOutcome{}, errors.New("recorded runner process generation required")
	}
	runner := host.ProcessIdentity{PID: int(run.OwnerPID), StartIdentity: run.OwnerStartIdentity}
	live, err := h.matches(runner)
	if err != nil {
		return ShutdownOutcome{}, err
	}
	if live {
		if err := h.terminate(runner); err != nil {
			return ShutdownOutcome{}, err
		}
		for {
			live, err = h.matches(runner)
			if err != nil {
				return ShutdownOutcome{}, err
			}
			remaining := deadline.Sub(h.Now())
			if !live || remaining <= 0 {
				break
			}
			time.Sleep(min(5*time.Millisecond, remaining))
		}
	}
	notes := []string{"runner control shutdown unavailable; descendant cleanup requires explicit reconciliation"}
	if live {
		notes = append(notes, "owned runner termination remains unconfirmed")
	}
	return NewShutdownOutcome(nil, notes), nil
}

func shutdownLaunchControl(run broker.RunRecord, deadline time.Time) (control.ShutdownReply, error) {
	paths, err := artifact.ForRun(run.DatabaseIdentity, run.RunID)
	if err != nil {
		return control.ShutdownReply{}, err
	}
	client, err := control.Connect(paths.ControlSocket, deadline)
	if err != nil {
		return control.ShutdownReply{}, err
	}
	defer client.Close()
	return client.Shutdown(artifact.ControlIdentityFromRun(run), deadline)
}

func launchShutdownOutcome(reply control.ShutdownReply) (ShutdownOutcome, error) {
	outcome := ShutdownOutcome{CleanupState: reply.CleanupState, Diagnostics: reply.Diagnostics}
	if reply.NativeExit != nil {
		var kind ChildExitKind
		switch reply.NativeExit.Kind {
		case "Code":
			kind = ChildExitCode
		case "Signal":
			kind = ChildExitSignal
		default:
			return ShutdownOutcome{}, control.ErrShutdownReply
		}
		outcome.NativeExit = &ChildExit{Kind: kind, Value: reply.NativeExit.Value}
	}
	return outcome, nil
}

func terminateLaunchRunner(identity host.ProcessIdentity) error {
	process, err := os.FindProcess(identity.PID)
	if err != nil {
		if errors.Is(err, os.ErrProcessDone) {
			return nil
		}
		return err
	}
	defer process.Release()
	matches, err := identity.Matches()
	if err != nil || !matches {
		return err
	}
	err = process.Signal(syscall.SIGTERM)
	if errors.Is(err, os.ErrProcessDone) {
		return nil
	}
	return err
}
