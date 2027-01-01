//go:build darwin || linux

package director

import (
	"context"
	"errors"
	"fmt"
	"os"
	"time"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
)

type relayAttachmentResolver = func(context.Context, host.ProcessIdentity, []string, string, storage.Identity) (*RelayAttachment, error)

func NewRelayAttachmentResolver(databaseURL *string) relayAttachmentResolver {
	return NewRelayAttachmentResolverWithParser(databaseURL, nil)
}

func NewRelayAttachmentResolverWithParser(databaseURL *string, isLaunchArgv func([]string) (bool, error)) relayAttachmentResolver {
	if isLaunchArgv == nil {
		isLaunchArgv = func([]string) (bool, error) {
			return false, errors.New("cannot identify ancestor CAFleet command")
		}
	}
	return newRelayAttachmentResolver(databaseURL, func(ctx context.Context) (mux.CallerAncestry, error) {
		return relayLaunchAncestry(ctx, isLaunchArgv)
	})
}

func newRelayAttachmentResolver(databaseURL *string, readAncestry func(context.Context) (mux.CallerAncestry, error)) relayAttachmentResolver {
	var selectedURL *string
	if databaseURL != nil {
		selectedURL = new(*databaseURL)
	}
	return func(ctx context.Context, child host.ProcessIdentity, argv []string, name string, database storage.Identity) (*RelayAttachment, error) {
		return resolveRelayAttachment(ctx, child, argv, name, database, selectedURL, readAncestry)
	}
}

func resolveRelayAttachment(ctx context.Context, child host.ProcessIdentity, argv []string, name string,
	requested storage.Identity, databaseURL *string, readAncestry func(context.Context) (mux.CallerAncestry, error),
) (attachment *RelayAttachment, err error) {
	ctx, cancel := context.WithTimeout(ctx, attachmentRequestBudget)
	defer cancel()
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	deadline, _ := ctx.Deadline()
	version, executable, err := probeRelayChild(child, argv, name, deadline)
	if err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	url, err := config.DatabaseURL(databaseURL)
	if err != nil {
		return nil, err
	}
	path, err := config.DatabasePath(url)
	if err != nil {
		return nil, err
	}
	conn, err := storage.Invocation(path, deadline)
	if err != nil {
		return nil, err
	}
	defer func() {
		if attachment == nil {
			if closeErr := conn.Close(); closeErr != nil {
				err = errors.Join(err, fmt.Errorf("close Director attachment registry: %w", closeErr))
			}
		}
	}()
	priorInterrupt := conn.GetInterrupt()
	conn.SetInterrupt(ctx)
	database, err := storage.ReadIdentity(conn)
	conn.SetInterrupt(priorInterrupt)
	if err != nil {
		return nil, err
	}
	if !database.Same(requested) {
		return nil, errors.New("runtime database identity changed")
	}
	server, pane, err := resolveRelayPane(ctx, deadline, readAncestry)
	if err != nil {
		return nil, err
	}
	if err := requireRelayChildExecutable(child, executable); err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return &RelayAttachment{
		Conn: conn, Close: conn.Close, Database: database, Agent: name, Version: version,
		Native: child, Server: server, Context: pane,
	}, nil
}

func probeRelayChild(child host.ProcessIdentity, argv []string, name string, deadline time.Time) (string, os.FileInfo, error) {
	agent, ok := backend.Lookup(name)
	if !ok {
		return "", nil, fmt.Errorf("unknown coding agent %q", name)
	}
	cwd, err := os.Getwd()
	if err != nil {
		return "", nil, err
	}
	executable, err := host.ResolveLaunchExecutable(name, cwd)
	if err != nil {
		return "", nil, err
	}
	expected, err := os.Stat(executable)
	if err != nil {
		return "", nil, err
	}
	if err := requireRelayChildExecutable(child, expected); err != nil {
		return "", nil, err
	}
	if agent == backend.OpenCode && (len(argv) < 3 || argv[1] != "mini" || argv[2] != "--standalone") {
		return "", nil, errors.New("OpenCode Director registration requires 'cafleet launch -- opencode mini --standalone'")
	}
	probeDeadline := time.Now().Add(2 * time.Second)
	if deadline.Before(probeDeadline) {
		probeDeadline = deadline
	}
	version, err := backend.ProbeNativeVersion(name, executable, probeDeadline)
	if err != nil {
		return "", nil, err
	}
	afterProbe, err := os.Stat(executable)
	if err != nil {
		return "", nil, err
	}
	if !os.SameFile(expected, afterProbe) {
		return "", nil, errors.New("coding agent executable changed during Director attachment")
	}
	if err := requireRelayVersion(agent, version); err != nil {
		return "", nil, err
	}
	return version, expected, nil
}

func requireRelayChildExecutable(child host.ProcessIdentity, expected os.FileInfo) error {
	matches, err := host.ProcessExecutableMatches(child, expected)
	if err != nil {
		return err
	}
	if !matches {
		return errors.New("PTY child does not match the requested coding agent")
	}
	return nil
}

type relayPaneReader interface {
	PaneProcess(string) (*int64, error)
	PaneContext(string) (*mux.PaneContext, error)
}

func resolveRelayPane(ctx context.Context, deadline time.Time, readAncestry func(context.Context) (mux.CallerAncestry, error)) (mux.CallerServer, mux.PaneContext, error) {
	var server mux.CallerServer
	var pane mux.PaneContext
	ancestry, err := readAncestry(ctx)
	if err != nil {
		return server, pane, err
	}
	const launchAdvice = "start cafleet launch from the intended Director pane"
	if shared := ancestry.SharedServer(); shared != nil {
		return server, pane, fmt.Errorf("cafleet launch cannot verify this session's pane: a shared %s server (pid %d) runs this command, so its multiplexer environment can belong to another pane; %s",
			shared.Label, shared.PID, launchAdvice)
	}
	env, err := mux.ReadCallerEnvironment()
	if err != nil {
		return server, pane, err
	}
	runner := mux.WithDeadline(mux.SystemRunner{}, deadline, time.Now)
	server, err = mux.ResolveCallerServerWith(env, runner)
	if err != nil {
		return server, pane, err
	}
	variable := server.PaneVariable()
	paneID := env[variable]
	if paneID == "" {
		return server, pane, fmt.Errorf("cafleet launch cannot identify its %s pane because %s is not set; %s", server.Backend, variable, launchAdvice)
	}
	var reader relayPaneReader
	switch server.Backend {
	case "tmux":
		reader = mux.NewTmux(runner, server.Name)
	case "herdr":
		reader = mux.NewHerdr(runner, server.Name)
	default:
		panic("unregistered Director multiplexer " + server.Backend)
	}
	if err := ctx.Err(); err != nil {
		return server, pane, err
	}
	refusal, err := server.VerifyCallerPaneWith(paneID, ancestry, host.NestedPIDNamespace, reader.PaneProcess)
	if err != nil {
		return server, pane, err
	}
	if refusal != "" {
		return server, pane, fmt.Errorf("cafleet launch cannot verify that %s=%s is this session's pane: %s; %s", variable, paneID, refusal, launchAdvice)
	}
	if err := ctx.Err(); err != nil {
		return server, pane, err
	}
	current, err := reader.PaneContext(paneID)
	if err != nil {
		return server, pane, err
	}
	if current == nil || current.PaneID != paneID {
		return server, pane, errors.New("Director pane disappeared during registration")
	}
	return server, *current, nil
}

func relayLaunchAncestry(ctx context.Context, isLaunchArgv func([]string) (bool, error)) (mux.CallerAncestry, error) {
	ancestry := mux.WalkCaller(os.Getpid(), func(pid int) (*mux.CallerProcess, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		process, err := host.InspectProcess(pid)
		if err != nil || process == nil {
			return nil, err
		}
		argv, err := host.ProcessArgv(pid)
		if err != nil {
			return nil, err
		}
		current, err := process.Identity.Matches()
		if err != nil {
			return nil, err
		}
		if !current {
			return nil, fmt.Errorf("process %d changed during Director ancestry inspection", pid)
		}
		return &mux.CallerProcess{ParentPID: process.ParentPID, Argv: argv}, nil
	})
	err := ancestry.ValidateLaunch(func(pid int, argv []string) (bool, error) {
		if err := ctx.Err(); err != nil {
			return false, err
		}
		executable, same, err := host.ProcessExecutable(pid)
		if err != nil {
			return false, err
		}
		return mux.LaunchWrapperCandidate(same, executable, argv, isLaunchArgv)
	})
	return ancestry, err
}
