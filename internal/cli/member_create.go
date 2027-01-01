package cli

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

type memberCreateArgs struct {
	FleetID                                    int64
	Name, Description                          string
	CodingAgent, Model, Effort, PermissionMode *string
	Prompt, File                               *string
	JSON                                       bool
}

type memberCreateHost struct {
	runner       mux.CommandRunner
	ensureNative func(agent, resolvedMode string) (string, error)
	probeVersion func(agent, executable string, deadline time.Time) (string, error)
	cwd          func() (string, error)
	terminalSize func() (artifact.TerminalSize, error)
	creator      func() (host.ProcessIdentity, error)
	nonce        func() (string, error)
	launchHost   func(server mux.CallerServer, target mux.PaneTarget, cwd string) lifecycle.LaunchHost
}

func createMemberWithLayoutWait(conn *sqlite3.Conn, args memberCreateArgs, layoutWait time.Duration,
	explicitDatabaseURL *string, stdout, stderr io.Writer, host memberCreateHost,
) error {
	return createMemberWithInput(conn, args, layoutWait, explicitDatabaseURL, os.Stdin, stdout, stderr, host)
}

func createMemberWithInput(conn *sqlite3.Conn, args memberCreateArgs, layoutWait time.Duration,
	explicitDatabaseURL *string, stdin io.Reader, stdout, stderr io.Writer, inputs memberCreateHost,
) error {
	agent, policy, err := memberCreatePolicy(conn, args)
	if err != nil {
		return err
	}
	if (args.Prompt == nil) == (args.File == nil) {
		return commandResult{2, "Error: provide exactly one of PROMPT or --file.\n"}
	}
	body, err := (brokerArguments{position: args.Prompt, file: args.File}).readBody(stdin)
	if err != nil {
		return err
	}
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		return err
	}
	canonicalURL := "sqlite:///" + identity.CanonicalPath()
	selector, err := memberCreateSelector(identity.CanonicalPath())
	if err != nil {
		return err
	}
	layout, err := panelock.AcquireLayout(canonicalURL, args.FleetID, time.Now().Add(layoutWait))
	if err != nil {
		return err
	}
	if layout == nil {
		return fmt.Errorf("fleet %d pane layout remained busy for 60 seconds; member was not created.", args.FleetID)
	}
	var outcome lifecycle.LaunchOutcome
	var warning *string
	released := false
	err = host.WithDeferredTermination(func() (err error) {
		defer func() {
			err = errors.Join(err, layout.Close())
			released = true
		}()
		outcome, warning, err = launchCreatedMember(conn, args, explicitDatabaseURL, identity, agent, policy, selector, body, inputs)
		return err
	})
	if !released {
		err = errors.Join(err, layout.Close())
	}
	if warning != nil {
		_, _ = fmt.Fprintln(stderr, *warning)
	}
	if err != nil {
		return err
	}
	return writeCreatedMember(conn, stdout, args, outcome)
}

func memberCreatePolicy(conn *sqlite3.Conn, args memberCreateArgs) (backend.Agent, backend.LaunchPolicy, error) {
	requireFleet := broker.RequireLiveFleet
	if args.CodingAgent != nil {
		requireFleet = broker.RequireFleet
	}
	fleet, err := requireFleet(conn, args.FleetID)
	if err != nil {
		return "", backend.LaunchPolicy{}, err
	}
	if fleet.DeletedAt != nil {
		return "", backend.LaunchPolicy{}, fmt.Errorf("fleet %d is deleted", args.FleetID)
	}
	name := args.CodingAgent
	if name == nil {
		placement, err := broker.DirectorPlacement(conn, args.FleetID)
		if err != nil {
			return "", backend.LaunchPolicy{}, err
		}
		name = &placement.CodingAgent
	}
	agent, ok := backend.Lookup(*name)
	if !ok {
		return "", backend.LaunchPolicy{}, fmt.Errorf("invalid stored value for member_placements.coding_agent: %s", *name)
	}
	if err := agent.ValidateModel(args.Model); err != nil {
		return "", backend.LaunchPolicy{}, commandResult{2, "Error: " + err.Error() + "\n"}
	}
	if err := agent.ValidateEffort(args.Effort); err != nil {
		return "", backend.LaunchPolicy{}, commandResult{2, "Error: " + err.Error() + "\n"}
	}
	policy, err := agent.ResolvePolicy(args.PermissionMode)
	if err != nil {
		return "", backend.LaunchPolicy{}, commandResult{2, "Error: " + err.Error() + "\n"}
	}
	return agent, policy, nil
}

func launchCreatedMember(conn *sqlite3.Conn, args memberCreateArgs, explicitURL *string, identity storage.Identity,
	agent backend.Agent, policy backend.LaunchPolicy, selector, body string, inputs memberCreateHost,
) (_ lifecycle.LaunchOutcome, warning *string, err error) {
	deadline := time.Now().Add(10 * time.Second)
	var director broker.Placement
	err = storage.WithBudget(conn, deadline, func() (err error) {
		director, err = broker.DirectorPlacement(conn, args.FleetID)
		return err
	})
	if err != nil {
		return lifecycle.LaunchOutcome{}, nil, err
	}
	if director.MuxWindowID == nil || director.MuxWindowName == nil || director.MuxPaneID == nil {
		return lifecycle.LaunchOutcome{}, nil, errors.New("fleet layout is missing its Director window")
	}
	server := mux.CallerServer{Backend: director.Backend, Name: director.MuxServer}
	layout, err := memberCreateMux(server, mux.WithDeadline(inputs.runner, deadline, time.Now))
	if err != nil {
		return lifecycle.LaunchOutcome{}, nil, err
	}
	executable, err := inputs.ensureNative(string(agent), policy.ResolvedMode)
	if err != nil {
		return lifecycle.LaunchOutcome{}, nil, err
	}
	slot, err := chooseCreatedMemberSlot(conn, args.FleetID, director, layout, explicitURL, deadline)
	if err != nil {
		return lifecycle.LaunchOutcome{}, nil, err
	}
	target, priorOrdinal, err := memberCreateTarget(slot, director.MuxSession)
	if err != nil {
		return lifecycle.LaunchOutcome{}, nil, err
	}
	now := time.Now()
	if !now.Before(deadline) {
		return lifecycle.LaunchOutcome{}, nil, errors.New("operation exceeded its deadline")
	}
	versionDeadline := now.Add(2 * time.Second)
	if deadline.Before(versionDeadline) {
		versionDeadline = deadline
	}
	version, probeErr := inputs.probeVersion(string(agent), executable, versionDeadline)
	native := backend.NativeLaunchIdentity(agent, version, probeErr)
	warning = native.Warning
	env, err := agent.ForwardedConfig()
	if err != nil {
		return lifecycle.LaunchOutcome{}, warning, err
	}
	cwd, err := inputs.cwd()
	if err != nil {
		return lifecycle.LaunchOutcome{}, warning, fmt.Errorf("cannot resolve the working directory for pane spawn: %w", err)
	}
	if !utf8.ValidString(cwd) {
		return lifecycle.LaunchOutcome{}, warning, fmt.Errorf("cannot resolve the working directory for pane spawn: %s is not valid UTF-8", cwd)
	}
	size, err := inputs.terminalSize()
	if err != nil {
		return lifecycle.LaunchOutcome{}, warning, err
	}
	nonce, err := inputs.nonce()
	if err != nil {
		return lifecycle.LaunchOutcome{}, warning, fmt.Errorf("launch nonce unavailable: %w", err)
	}
	creator, err := inputs.creator()
	if err != nil {
		return lifecycle.LaunchOutcome{}, warning, err
	}
	pending := lifecycle.PendingMemberSpec{
		FleetID: args.FleetID, Name: args.Name, Description: args.Description, WindowName: slot.WindowName,
		AdvancesWindowOrdinalFrom: priorOrdinal,
		Placement: broker.Placement{
			Backend: server.Backend, MuxServer: server.Name, MuxSession: director.MuxSession, CodingAgent: string(agent),
			WindowOrdinal: slot.Ordinal, ColumnSide: broker.ColumnSide(slot.Side),
		},
	}
	settings := lifecycle.RunSettings{DatabaseIdentity: identity, Creator: creator, LaunchNonce: nonce,
		RequestedMode: policy.RequestedMode, ResolvedMode: policy.ResolvedMode, NativeVersion: native.NativeVersion}
	launch := inputs.launchHost(server, target, cwd)
	if closer, ok := launch.(io.Closer); ok {
		defer closer.Close()
	}
	outcome, err := lifecycle.CreateRegistered(conn, pending, settings,
		func(conn *sqlite3.Conn, member *lifecycle.PendingRegistration) (*artifact.RunArtifacts, artifact.SpawnSpec, error) {
			prompt := memberCreatePrompt(member.Run, selector, body)
			argv, err := agent.LaunchArgv(executable, prompt, mux.MemberPaneName(member.Run.MemberID, args.Name),
				args.Model, args.Effort, policy)
			if err != nil {
				return nil, artifact.SpawnSpec{}, err
			}
			artifacts, err := artifact.CreateRunArtifacts(conn, member.Run.RunID, deadline)
			if err != nil {
				return nil, artifact.SpawnSpec{}, err
			}
			environment := [][2]string{}
			if env != nil {
				environment = append(environment, *env)
			}
			return artifacts, artifact.SpawnSpec{Argv: argv, Cwd: cwd, Environment: environment, Size: size}, nil
		}, launch, deadline)
	return outcome, warning, err
}

func memberCreateSelector(canonical string) (string, error) {
	defaultURL, err := config.DatabaseURL(nil)
	if err != nil {
		return "", err
	}
	defaultPath, err := config.DatabasePath(defaultURL)
	if err != nil {
		return "", err
	}
	if path, err := filepath.EvalSymlinks(defaultPath); err == nil && path == canonical {
		return "default", nil
	}
	if strings.ContainsAny(canonical, "\r\n") {
		return "", errors.New("the member startup database URL must fit on one line")
	}
	return "sqlite:///" + canonical, nil
}

func memberCreatePrompt(run broker.RunRecord, selector, body string) string {
	ready := fmt.Sprintf("cafleet message send --from-member-id %d --to-member-id %d \"ready\"", run.MemberID, run.DirectorMemberID)
	if selector != "default" {
		word := config.ShellWord(selector)
		if word == selector {
			word = "'" + word + "'"
		}
		ready += " --database-url " + word
	}
	return fmt.Sprintf("FLEET ID: %d\nDIRECTOR MEMBER ID: %d\nYOUR MEMBER ID: %d\nCODING AGENT: %s\nDATABASE URL: %s\nREADY COMMAND: %s\n\n%s",
		run.FleetID, run.DirectorMemberID, run.MemberID, run.Backend, selector, ready, body)
}

func writeCreatedMember(conn *sqlite3.Conn, stdout io.Writer, args memberCreateArgs, created lifecycle.LaunchOutcome) error {
	runtime, err := broker.GetRuntimeSnapshot(conn, created.Run.RunID)
	if err != nil {
		return err
	}
	placement := created.Placement
	if args.JSON {
		return writeBrokerJSON(stdout, struct {
			MemberID     int64               `json:"member_id"`
			Name         string              `json:"name"`
			Description  string              `json:"description"`
			Status       string              `json:"status"`
			RegisteredAt string              `json:"registered_at"`
			Placement    memberPlacementJSON `json:"placement"`
			Runtime      runtimeSnapshotJSON `json:"runtime"`
		}{created.Run.MemberID, args.Name, args.Description, "active", created.Member.RegisteredAt,
			memberPlacement(placement), projectRuntimeSnapshot(runtime)})
	}
	pane := memberPending
	if placement.MuxPaneID != nil {
		pane = *placement.MuxPaneID
	}
	return writeOutput(stdout, fmt.Sprintf("%d %s backend=%s pane=%s window=%s\nRuntime: run=%d mode=%s status=%s\n",
		created.Run.MemberID, args.Name, placement.CodingAgent, pane, memberWindowLabel(placement.MuxWindowName),
		runtime.Run.RunID, runtime.Run.ResolvedMode, runtime.Run.Status))
}

func nativeMemberCreateHost() memberCreateHost {
	runner := mux.SystemRunner{}
	return memberCreateHost{
		runner: runner, ensureNative: backend.EnsureAvailable, probeVersion: backend.ProbeNativeVersion, cwd: os.Getwd,
		terminalSize: memberCreateTerminalSize,
		creator: func() (host.ProcessIdentity, error) {
			current, err := host.InspectProcess(os.Getpid())
			if err != nil {
				return host.ProcessIdentity{}, err
			}
			if current == nil || current.Zombie {
				return host.ProcessIdentity{}, errors.New("creator process generation is unavailable")
			}
			return current.Identity, nil
		},
		nonce: func() (string, error) {
			var raw [32]byte
			if _, err := rand.Read(raw[:]); err != nil {
				return "", err
			}
			return hex.EncodeToString(raw[:]), nil
		},
		launchHost: func(server mux.CallerServer, target mux.PaneTarget, cwd string) lifecycle.LaunchHost {
			return lifecycle.NewNativeLaunchHost(server, runner, target, cwd)
		},
	}
}

func memberCreateTerminalSize() (artifact.TerminalSize, error) {
	size, err := unix.IoctlGetWinsize(int(os.Stdin.Fd()), unix.TIOCGWINSZ)
	if errors.Is(err, unix.ENOTTY) || errors.Is(err, unix.EBADF) {
		return artifact.TerminalSize{Rows: 24, Cols: 80}, nil
	}
	if err != nil {
		return artifact.TerminalSize{}, err
	}
	return artifact.TerminalSize{Rows: size.Row, Cols: size.Col}, nil
}
