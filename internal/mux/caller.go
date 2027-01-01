package mux

import (
	"errors"
	"fmt"
	"os"
	"slices"
	"strings"
	"unicode/utf8"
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

func ResolveCallerServer(env CallerEnvironment) (CallerServer, error) {
	var server CallerServer
	switch {
	case env["HERDR_ENV"] != "" && env["TMUX"] != "":
		return server, errors.New("ambiguous multiplexer environment: both HERDR_ENV and TMUX are set; unset the one that does not belong to this session")
	case env["TMUX"] != "":
		server = CallerServer{Backend: tmux, Name: callerTmuxSocket(env["TMUX"])}
	case env["HERDR_ENV"] != "":
		session, err := callerHerdrSession(env)
		if err != nil {
			return server, err
		}
		server = CallerServer{Backend: herdr, Name: session}
	default:
		return server, errors.New("no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session")
	}
	if !(SystemRunner{}).BinaryExists(server.Backend) {
		return CallerServer{}, fmt.Errorf("%s binary not found on PATH", server.Backend)
	}
	return server, nil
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
		for i, token := range entry.argv {
			program := token[strings.LastIndexByte(token, '/')+1:]
			if program == "codex" && slices.Contains(entry.argv[i+1:], "app-server") {
				return &CallerSharedServer{Label: "codex app-server", PID: entry.pid}
			}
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
