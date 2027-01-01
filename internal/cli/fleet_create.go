package cli

import (
	"errors"
	"fmt"
	"os"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/director"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/install"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/ncruces/go-sqlite3"
)

const (
	fleetCreateSummary     = "Register the calling Director in a new fleet"
	fleetCreatePath        = "cafleet fleet create"
	fleetCreateNameFlag    = "--name"
	fleetCreateNameOption  = fleetCreateNameFlag + " <NAME>"
	fleetCreateAgentFlag   = "--coding-agent"
	fleetCreateAgentOption = fleetCreateAgentFlag + " <CODING_AGENT>"
	fleetCreateArguments   = " " + fleetCreateNameOption + " " + fleetCreateAgentOption
	fleetCreateUsage       = fleetCreatePath + " [OPTIONS]" + fleetCreateArguments
)

var fleetCreateCommand = commandSpec{
	usage:   fleetCreateUsage,
	options: []string{fleetCreateNameFlag, fleetCreateAgentFlag, "--json"},
	help: fleetCreateSummary + `

Usage: ` + fleetCreateUsage + `

Options:
      --database-url <URL>           ` + databaseHelp + `
      --name <NAME>                  Fleet name
      --coding-agent <CODING_AGENT>  Director's coding agent [possible values: ` + strings.Join(install.Agents(), ", ") + `]
      --json                         Output in JSON format
  -h, --help                         Print help
`,
	validate: validateArguments(parseFleetCreate),
}

func init() {
	// Launch ancestry validation reads the same command tree as normal dispatch.
	fleetCreateCommand.run = runFleetCreate
}

type fleetCreateOptions struct {
	name, agent string
	jsonOutput  bool
}

func parseFleetCreate(ctx *commandContext, args []string) (fleetCreateOptions, error) {
	var options fleetCreateOptions
	var nameSet, agentSet bool
	var flags []string
	agents := install.Agents()
	choices := strings.Join(agents, ", ")
	for len(args) > 0 {
		if args[0] == "--" {
			if len(args) > 1 {
				return options, usageError(fleetCreateUsage, "unexpected argument '%s' found", args[1])
			}
			break
		}
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return options, err
		}
		if handled {
			flags = append(flags, brokerDatabaseOption)
			args = rest
			continue
		}
		argument := args[0]
		name, value, assigned := strings.Cut(argument, "=")
		args = args[1:]
		var label, values string
		var alreadySet bool
		switch name {
		case fleetCreateNameFlag:
			label, alreadySet = fleetCreateNameOption, nameSet
		case fleetCreateAgentFlag:
			label, alreadySet, values = fleetCreateAgentOption, agentSet, choices
		case "--json":
			if assigned {
				return options, usageError(fleetCreatePath+fleetCreateArguments+" --json",
					"unexpected value '%s' for '--json' found; no more were expected", value)
			}
			if options.jsonOutput {
				return options, usageError(fleetCreateUsage, "the argument '--json' cannot be used multiple times")
			}
			options.jsonOutput = true
			flags = append(flags, name)
			continue
		default:
			usage := fleetCreateUsage
			if strings.HasPrefix(argument, "-") && (len(flags) > 0 || nameSet || agentSet) {
				usage = fleetCreatePath + fleetCreateArguments
				if len(flags) > 0 {
					usage += " " + strings.Join(flags, " ")
				}
			}
			return options, unexpectedOption(usage, argument)
		}
		if !assigned {
			if len(args) == 0 || !optionValue(args[0]) {
				return options, ctx.missingOptionValue(args, label, values)
			}
			value, args = args[0], args[1:]
		}
		if alreadySet {
			return options, usageError(fleetCreateUsage, "the argument '%s' cannot be used multiple times", label)
		}
		if !utf8.ValidString(value) {
			return options, usageError(fleetCreateUsage, "invalid UTF-8 was detected in one or more arguments")
		}
		if name == fleetCreateAgentFlag {
			if !slices.Contains(agents, value) {
				return options, invalidOptionValue(label, value, choices)
			}
			options.agent, agentSet = value, true
		} else {
			options.name, nameSet = value, true
		}
	}
	var missing []string
	if !nameSet {
		missing = append(missing, fleetCreateNameOption)
	}
	if !agentSet {
		missing = append(missing, fleetCreateAgentOption)
	}
	if len(missing) != 0 {
		usage := fleetCreatePath + fleetCreateArguments
		if len(flags) > 0 {
			usage += " " + strings.Join(flags, " ")
		}
		return options, usageError(usage, "the following required arguments were not provided: %s", strings.Join(missing, ", "))
	}
	return options, nil
}

func runFleetCreate(ctx commandContext, args []string) error {
	options, err := parseFleetCreate(&ctx, args)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		fleet, err := createFleetWith(conn, options.name, options.agent, fleetCreateHost{
			callerPID: os.Getpid(), lookup: fleetCreateProcess, isWrapper: fleetCreateWrapper,
			nestedPIDNamespace: host.NestedPIDNamespace, runner: mux.SystemRunner{},
		})
		if err != nil {
			return err
		}
		if options.jsonOutput {
			return writeBrokerJSON(ctx.stdout, projectCreatedFleet(fleet))
		}
		return writeOutput(ctx.stdout, fmt.Sprintf("%d director=%d\n", fleet.FleetID, fleet.Director.MemberID))
	})
}

type fleetCreateHost struct {
	callerPID          int
	lookup             func(int) (*mux.CallerProcess, error)
	isWrapper          func(pid int, argv []string) (bool, error)
	nestedPIDNamespace func() (bool, error)
	runner             mux.CommandRunner
}

func fleetCreateProcess(pid int) (*mux.CallerProcess, error) {
	process, err := host.InspectProcess(pid)
	if err != nil || process == nil {
		return nil, err
	}
	argv, err := host.ProcessArgv(pid)
	if err != nil {
		return nil, err
	}
	confirmed, err := host.InspectProcess(pid)
	if err != nil {
		return nil, err
	}
	if confirmed == nil || process.Identity != confirmed.Identity || process.ParentPID != confirmed.ParentPID || process.Zombie != confirmed.Zombie {
		return nil, fmt.Errorf("process %d ancestry changed during argument verification", pid)
	}
	return &mux.CallerProcess{ParentPID: process.ParentPID, Argv: argv}, nil
}

func fleetCreateWrapper(pid int, argv []string) (bool, error) {
	exe, same, err := host.ProcessExecutable(pid)
	if err != nil {
		return false, err
	}
	return mux.LaunchWrapperCandidate(same, exe, argv, isLaunchArgv)
}

func discoverFleetRegistration(conn *sqlite3.Conn, agent string, ancestry mux.CallerAncestry, inputs fleetCreateHost) (director.Registration, error) {
	var empty director.Registration
	index, pid, err := ancestry.RequireLaunchWrapper(inputs.isWrapper)
	if err != nil {
		return empty, err
	}
	runner, err := host.InspectProcess(pid)
	if err != nil {
		return empty, err
	}
	if runner == nil || runner.Zombie {
		return empty, errors.New("cafleet launch ancestor exited")
	}
	if runner.Identity.PID != os.Getpid() {
		if err := director.RequestAttachment(runner.Identity, agent, conn); err != nil {
			return empty, err
		}
	}
	session, _, err := director.ReadSession(conn, runner.Identity)
	if err != nil {
		return empty, err
	}
	if session.Native == nil {
		return empty, errors.New("cafleet launch is still starting; retry fleet create")
	}
	if session.Agent != agent {
		return empty, errors.New("coding agent does not match cafleet launch")
	}
	if err := ancestry.RequireNativeChild(index, session.Native.PID); err != nil {
		return empty, err
	}
	if shared := ancestry.OuterFrom(index).SharedServer(); shared != nil {
		return empty, fmt.Errorf("cafleet fleet create cannot verify this session's pane: a shared %s server (pid %d) runs this command, so its multiplexer environment can belong to another pane; start cafleet launch from the intended Director pane",
			shared.Label, shared.PID)
	}
	registration := director.Registration{Session: session}
	return registration, registration.RequireUnbound(conn)
}

type fleetCreateMux interface {
	PaneContext(string) (*mux.PaneContext, error)
	PaneProcess(string) (*int64, error)
	WindowName(string) (string, error)
}

func newFleetCreateMux(server mux.CallerServer, runner mux.CommandRunner) (fleetCreateMux, error) {
	switch server.Backend {
	case "tmux":
		return mux.NewTmux(runner, server.Name), nil
	case "herdr":
		return mux.NewHerdr(runner, server.Name), nil
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", server.Backend)
	}
}

func createFleetWith(conn *sqlite3.Conn, name, agent string, inputs fleetCreateHost) (broker.CreatedFleet, error) {
	ancestry := mux.WalkCaller(inputs.callerPID, inputs.lookup)
	registration, err := discoverFleetRegistration(conn, agent, ancestry, inputs)
	if err != nil {
		return broker.CreatedFleet{}, err
	}
	session := registration.Session
	server, context := session.Server, session.Context
	paneReader, err := newFleetCreateMux(server, inputs.runner)
	if err != nil {
		return broker.CreatedFleet{}, err
	}
	if !inputs.runner.BinaryExists(server.Backend) {
		return broker.CreatedFleet{}, fmt.Errorf("%s binary not found on PATH", server.Backend)
	}
	actual, err := paneReader.PaneContext(context.PaneID)
	if err != nil {
		return broker.CreatedFleet{}, err
	}
	if actual == nil || *actual != context {
		return broker.CreatedFleet{}, errors.New("cafleet fleet create pane context does not match cafleet launch")
	}
	refusal, err := server.VerifyCallerPaneWith(context.PaneID, ancestry, inputs.nestedPIDNamespace, paneReader.PaneProcess)
	if err != nil {
		return broker.CreatedFleet{}, err
	}
	if refusal != "" {
		return broker.CreatedFleet{}, errors.New("cafleet fleet create cannot verify cafleet launch pane")
	}

	bindingWritten := false
	fleet, err := broker.RegisterFleet(conn, name, func(tx *sqlite3.Conn, fleetID int64) (broker.Placement, error) {
		if err := registration.RequireUnbound(tx); err != nil {
			return broker.Placement{}, err
		}
		bounded := mux.WithDeadline(inputs.runner, time.Now().Add(brokerDBBudget), time.Now)
		reader, err := newFleetCreateMux(server, bounded)
		if err != nil {
			return broker.Placement{}, err
		}
		label, err := reader.WindowName(context.WindowID)
		if err != nil {
			return broker.Placement{}, err
		}
		current, err := reader.PaneContext(context.PaneID)
		if err != nil {
			return broker.Placement{}, err
		}
		if current == nil || *current != context {
			return broker.Placement{}, fmt.Errorf("Director pane context changed during window label read: expected %s, found %s",
				fleetCreateContext(&context), fleetCreateContext(current))
		}
		if err := registration.Bind(tx, fleetID); err != nil {
			return broker.Placement{}, err
		}
		bindingWritten = true
		return broker.Placement{
			Backend: server.Backend, MuxServer: server.Name, MuxSession: context.Session, CodingAgent: agent,
			MuxWindowID: &context.WindowID, MuxWindowName: &label, MuxPaneID: &context.PaneID,
			WindowOrdinal: 0, ColumnSide: "left",
		}, nil
	})
	if err != nil && bindingWritten {
		binding, readErr := session.Binding(conn)
		if readErr != nil {
			err = fmt.Errorf("%w\ncannot confirm registration: %v; check 'cafleet fleet list' with the selected database", err, readErr)
		} else if binding != nil {
			err = fmt.Errorf("%w\ncafleet launch is bound to fleet %d director=%d; inspect 'cafleet fleet list' before retrying",
				err, binding.FleetID, binding.DirectorID)
		}
	}
	return fleet, err
}

func fleetCreateContext(context *mux.PaneContext) string {
	if context == nil {
		return "none"
	}
	return fmt.Sprintf("session=%q window_id=%q pane_id=%q", context.Session, context.WindowID, context.PaneID)
}

type createdFleetJSON struct {
	FleetID   int64               `json:"fleet_id"`
	Name      string              `json:"name"`
	CreatedAt string              `json:"created_at"`
	Director  createdDirectorJSON `json:"director"`
}

type createdDirectorJSON struct {
	MemberID     int64                `json:"member_id"`
	Name         string               `json:"name"`
	Description  string               `json:"description"`
	Status       string               `json:"status"`
	RegisteredAt string               `json:"registered_at"`
	Kind         broker.MemberKind    `json:"kind"`
	Placement    memberPlacementJSON  `json:"placement"`
	Runtime      *runtimeSnapshotJSON `json:"runtime"`
}

func projectCreatedFleet(fleet broker.CreatedFleet) createdFleetJSON {
	created := fleet.Director
	director := createdDirectorJSON{
		MemberID: created.MemberID, Name: created.Name, Description: created.Description, Status: "active",
		RegisteredAt: created.RegisteredAt, Kind: created.Kind, Placement: memberPlacement(created.Placement),
	}
	if created.Runtime != nil {
		runtime := projectRuntimeSnapshot(*created.Runtime)
		director.Runtime = &runtime
	}
	return createdFleetJSON{FleetID: fleet.FleetID, Name: fleet.Name, CreatedAt: fleet.CreatedAt, Director: director}
}
