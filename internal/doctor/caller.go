package doctor

import (
	"fmt"
	"os"

	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
)

const doctorCallerAdvice = "; start cafleet launch from the intended Director pane"

type callerProcess = mux.CallerProcess

func CallerChecks() []Check {
	return callerChecksWith(os.Getpid(), inspectCallerProcess, host.NestedPIDNamespace)
}

func inspectCallerProcess(pid int) (*callerProcess, error) {
	before, err := host.InspectProcess(pid)
	if err != nil || before == nil {
		return nil, err
	}
	argv, err := host.ProcessArgv(pid)
	if err != nil || argv == nil {
		return nil, err
	}
	after, err := host.InspectProcess(pid)
	if err != nil {
		return nil, err
	}
	if after == nil || before.Identity != after.Identity || before.ParentPID != after.ParentPID {
		return nil, fmt.Errorf("process %d changed during caller inspection", pid)
	}
	return &callerProcess{ParentPID: before.ParentPID, Argv: argv}, nil
}

func callerChecksWith(ownPID int, lookup func(int) (*callerProcess, error), nestedPIDNamespace func() (bool, error)) []Check {
	env, err := mux.ReadCallerEnvironment()
	if err != nil {
		return callerUnavailable(err)
	}
	ancestry := mux.WalkCaller(ownPID, lookup)
	if shared := ancestry.SharedServer(); shared != nil {
		server := fmt.Sprintf("a shared %s server (pid %d)", shared.Label, shared.PID)
		return callerRows("info", "not checked: "+server+" supplies the caller environment", "warn",
			"cannot verify this session's pane: "+server+" runs this command, so its multiplexer environment can belong to another pane"+doctorCallerAdvice)
	}
	server, err := mux.ResolveCallerServer(env)
	if err != nil {
		return callerUnavailable(err)
	}
	variable := server.PaneVariable()
	status, detail := readCallerPane(server, variable, env[variable], ancestry, nestedPIDNamespace)
	return callerRows("ok", fmt.Sprintf("%s server=%s", server.Backend, server.Name), status, detail)
}

func readCallerPane(server mux.CallerServer, variable, pane string, ancestry mux.CallerAncestry, nestedPIDNamespace func() (bool, error)) (status, detail string) {
	if pane == "" {
		return "warn", fmt.Sprintf("cannot identify its %s pane because %s is not set", server.Backend, variable) + doctorCallerAdvice
	}
	refusal, err := server.VerifyCallerPane(pane, ancestry, nestedPIDNamespace)
	if err != nil {
		return "error", err.Error()
	}
	if refusal != "" {
		return "warn", fmt.Sprintf("cannot verify that %s=%s is this session's pane: %s", variable, pane, refusal) + doctorCallerAdvice
	}
	context, err := server.PaneContext(pane)
	if err != nil {
		return "error", err.Error()
	}
	if context == nil {
		return "error", fmt.Sprintf("pane %s was not found on the %s server %s", pane, server.Backend, server.Name)
	}
	return "ok", fmt.Sprintf("%s=%s session=%s window=%s", variable, context.PaneID, context.Session, context.WindowID)
}

func callerUnavailable(err error) []Check {
	return callerRows("error", err.Error(), "info", "unavailable: the multiplexer is unavailable")
}

func callerRows(muxStatus, muxDetail, paneStatus, paneDetail string) []Check {
	return []Check{
		{Name: "multiplexer", Status: muxStatus, Detail: muxDetail},
		{Name: "multiplexer.caller_pane", Status: paneStatus, Detail: paneDetail},
	}
}
