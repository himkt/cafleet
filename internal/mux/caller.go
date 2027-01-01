package mux

import (
	"errors"
	"fmt"
	"os"
	"strings"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/backend"
)

const (
	tmux                = "tmux"
	herdr               = "herdr"
	defaultHerdrSession = "default"
	maxCallerAncestry   = 4096
)

type CallerEnvironment map[string]string

func ReadCallerEnvironment() (CallerEnvironment, error) {
	env := make(CallerEnvironment)
	for _, key := range [...]string{"TMUX", "TMUX_PANE", "HERDR_ENV", "HERDR_SESSION", "HERDR_SOCKET_PATH", "HERDR_PANE_ID"} {
		value, ok := os.LookupEnv(key)
		if !utf8.ValidString(value) {
			return nil, fmt.Errorf("%s is not valid UTF-8", key)
		}
		if ok {
			env[key] = value
		}
	}
	return env, nil
}

type CallerServer struct {
	Backend string
	Name    string
}

func DetectCallerBackend(env CallerEnvironment) (string, error) {
	switch {
	case env["HERDR_ENV"] != "" && env["TMUX"] != "":
		return "", errors.New("ambiguous multiplexer environment: both HERDR_ENV and TMUX are set; unset the one that does not belong to this session")
	case env["TMUX"] != "":
		return tmux, nil
	case env["HERDR_ENV"] != "":
		return herdr, nil
	default:
		return "", errors.New("no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session")
	}
}

func ResolveCallerServer(env CallerEnvironment) (CallerServer, error) {
	return ResolveCallerServerWith(env, SystemRunner{})
}

func ResolveCallerServerWith(env CallerEnvironment, runner CommandRunner) (CallerServer, error) {
	backend, err := DetectCallerBackend(env)
	if err != nil {
		return CallerServer{}, err
	}
	var name string
	switch backend {
	case tmux:
		name = callerTmuxSocket(env["TMUX"])
	case herdr:
		name, err = callerHerdrSession(env, runner)
		if err != nil {
			return CallerServer{}, err
		}
	default:
		panic("unregistered caller multiplexer " + backend)
	}
	if !runner.BinaryExists(backend) {
		return CallerServer{}, fmt.Errorf("%s binary not found on PATH", backend)
	}
	return CallerServer{Backend: backend, Name: name}, nil
}

func callerTmuxSocket(value string) string {
	for range 2 {
		comma := strings.LastIndexByte(value, ',')
		if comma < 0 {
			break
		}
		value = value[:comma]
	}
	return value
}

func (s CallerServer) PaneVariable() string {
	switch s.Backend {
	case tmux:
		return "TMUX_PANE"
	case herdr:
		return "HERDR_PANE_ID"
	default:
		panic("unknown multiplexer backend: " + s.Backend)
	}
}

type CallerProcess struct {
	ParentPID int
	Argv      []string
}

type callerAncestor struct {
	pid  int
	argv []string
}

type CallerAncestry struct {
	entries    []callerAncestor
	stoppedPID int
	err        error
}

func WalkCaller(pid int, lookup func(int) (*CallerProcess, error)) CallerAncestry {
	var walk CallerAncestry
	for pid != 1 {
		if len(walk.entries) == maxCallerAncestry {
			walk.stoppedPID = walk.entries[len(walk.entries)-1].pid
			break
		}
		entry, err := lookup(pid)
		if err != nil {
			walk.err = err
			break
		}
		if entry == nil {
			walk.stoppedPID = pid
			break
		}
		walk.entries = append(walk.entries, callerAncestor{pid: pid, argv: entry.Argv})
		if entry.ParentPID == 0 {
			walk.stoppedPID = pid
			break
		}
		pid = entry.ParentPID
	}
	return walk
}

type CallerSharedServer struct {
	Label string
	PID   int
}

func (walk CallerAncestry) SharedServer() *CallerSharedServer {
	for _, entry := range walk.entries {
		if label, ok := backend.Codex.SharedServerLabel(entry.argv); ok {
			return &CallerSharedServer{Label: label, PID: entry.pid}
		}
	}
	return nil
}

func (s CallerServer) VerifyCallerPane(pane string, walk CallerAncestry, nestedPIDNamespace func() (bool, error)) (refusal string, err error) {
	return s.VerifyCallerPaneWith(pane, walk, nestedPIDNamespace, s.PaneProcess)
}

func (s CallerServer) VerifyCallerPaneWith(pane string, walk CallerAncestry, nestedPIDNamespace func() (bool, error), readProcess func(string) (*int64, error)) (refusal string, err error) {
	pid, err := readProcess(pane)
	if err != nil {
		return "", err
	}
	if pid == nil {
		return fmt.Sprintf("the pane does not exist on the %s server %s", s.Backend, s.Name), nil
	}
	nested, err := nestedPIDNamespace()
	if err != nil {
		return "", err
	}
	if nested {
		return "this command runs in a nested PID namespace", nil
	}
	for _, entry := range walk.entries {
		if int64(entry.pid) == *pid {
			return "", nil
		}
	}
	if walk.err != nil {
		return fmt.Sprintf("the process ancestry could not be read: %v", walk.err), nil
	}
	if walk.stoppedPID != 0 {
		return fmt.Sprintf("the process ancestry stopped at pid %d before reaching pid 1", walk.stoppedPID), nil
	}
	return fmt.Sprintf("the pane's process %d is not an ancestor of this command", *pid), nil
}
