package mux

import (
	"bytes"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
)

type PaneContext struct {
	PaneID, Session, WindowID string
}

func (s CallerServer) PaneProcess(pane string) (*int64, error) {
	switch s.Backend {
	case tmux:
		out, err := s.tmuxDisplay(pane, "#{pane_id}|#{pane_pid}")
		if err != nil {
			return nil, err
		}
		echoed, value, ok := strings.Cut(strings.TrimSpace(out), "|")
		if !ok {
			return nil, unexpectedTmuxOutput(out)
		}
		if echoed != pane {
			return nil, nil
		}
		pid, err := strconv.ParseInt(value, 10, 64)
		if err != nil || pid <= 0 {
			return nil, unexpectedTmuxOutput(out)
		}
		return &pid, nil
	case herdr:
		result, err := s.herdrPaneRead("process-info", pane)
		if err != nil || result == nil {
			return nil, err
		}
		var pid *int64
		process := callerJSONObject(result["process_info"])
		if err := json.Unmarshal(process["shell_pid"], &pid); err != nil || pid == nil {
			return nil, errors.New("herdr pane process-info missing 'shell_pid' field")
		}
		return pid, nil
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", s.Backend)
	}
}

func (s CallerServer) PaneContext(pane string) (*PaneContext, error) {
	switch s.Backend {
	case tmux:
		out, err := s.tmuxDisplay(pane, "#{session_name}|#{window_id}|#{pane_id}")
		if err != nil {
			return nil, err
		}
		fields := strings.SplitN(strings.TrimSpace(out), "|", 3)
		if len(fields) != 3 {
			return nil, unexpectedTmuxOutput(out)
		}
		if fields[0] == "" || fields[1] == "" || fields[2] != pane {
			return nil, nil
		}
		return &PaneContext{PaneID: pane, Session: fields[0], WindowID: fields[1]}, nil
	case herdr:
		result, err := s.herdrPaneRead("current", pane)
		if err != nil || result == nil {
			return nil, err
		}
		return herdrPaneContext(result, pane)
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", s.Backend)
	}
}

func (s CallerServer) tmuxDisplay(pane, format string) (string, error) {
	return runCallerCommand(tmux, "-S", s.Name, "display-message", "-p", "-t", pane, format)
}

func unexpectedTmuxOutput(output string) error {
	return fmt.Errorf("unexpected tmux display-message output: %q", output)
}

func callerHerdrSession(env CallerEnvironment) (string, error) {
	if session := env["HERDR_SESSION"]; session != "" {
		return session, nil
	}
	socket := env["HERDR_SOCKET_PATH"]
	if socket == "" {
		return defaultHerdrSession, nil
	}
	out, err := runCallerCommand(herdr, "session", "list", "--json")
	if err != nil {
		return "", err
	}
	if !jsontext.Value(out).IsValid(jsontext.AllowDuplicateNames(true)) {
		return "", fmt.Errorf("herdr session list returned non-JSON output: %q", out)
	}
	var sessions []jsontext.Value
	listing := callerJSONObject([]byte(out))
	if err := json.Unmarshal(listing["sessions"], &sessions, jsontext.AllowDuplicateNames(true)); err != nil || sessions == nil {
		return "", errors.New("herdr session list missing 'sessions' field")
	}
	for _, session := range sessions {
		fields := callerJSONObject(session)
		path, ok := callerJSONString(fields["socket_path"])
		if !ok || path != socket {
			continue
		}
		name, ok := callerJSONString(fields["name"])
		if !ok || strings.TrimSpace(name) == "" {
			return "", errors.New("herdr session list returned an invalid session name")
		}
		return name, nil
	}
	return defaultHerdrSession, nil
}

func (s CallerServer) herdrPaneRead(action, pane string) (map[string]jsontext.Value, error) {
	out, err := runCallerCommand(herdr, "--session", s.Name, "pane", action, "--pane", pane)
	if err != nil {
		var commandErr *callerCommandFailure
		if errors.As(err, &commandErr) {
			payload := callerJSONObject([]byte(commandErr.stderr))
			code, _ := callerJSONString(callerJSONObject(payload["error"])["code"])
			if code == "pane_not_found" {
				return nil, nil
			}
		}
		return nil, err
	}
	if !jsontext.Value(out).IsValid(jsontext.AllowDuplicateNames(true)) {
		return nil, fmt.Errorf("herdr returned non-JSON output: %q", out)
	}
	result := callerJSONObject(callerJSONObject([]byte(out))["result"])
	if result == nil {
		return nil, fmt.Errorf("herdr output missing 'result' object: %q", out)
	}
	return result, nil
}

func herdrPaneContext(result map[string]jsontext.Value, requested string) (*PaneContext, error) {
	pane := callerJSONObject(result["pane"])
	identity := func(key string) (string, error) {
		value, ok := callerJSONString(pane[key])
		if !ok {
			return "", fmt.Errorf("herdr pane current missing '%s' field", key)
		}
		if strings.TrimSpace(value) == "" {
			return "", fmt.Errorf("pane current returned blank %s", key)
		}
		return value, nil
	}
	paneID, err := identity("pane_id")
	if err != nil {
		return nil, err
	}
	if paneID != requested {
		return nil, errors.New("pane current returned a different pane ID")
	}
	session, err := identity("workspace_id")
	if err != nil {
		return nil, err
	}
	window, err := identity("tab_id")
	if err != nil {
		return nil, err
	}
	return &PaneContext{PaneID: paneID, Session: session, WindowID: window}, nil
}

func callerJSONObject(raw []byte) map[string]jsontext.Value {
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(raw, &fields, jsontext.AllowDuplicateNames(true)); err != nil {
		return nil
	}
	return fields
}

func callerJSONString(raw []byte) (string, bool) {
	var value *string
	if err := json.Unmarshal(raw, &value); err != nil || value == nil {
		return "", false
	}
	return *value, true
}

func findCallerBinary(name string) string {
	for _, dir := range filepath.SplitList(os.Getenv("PATH")) {
		if !filepath.IsAbs(dir) {
			continue
		}
		candidate := strings.TrimRight(dir, "/") + "/" + name
		info, err := os.Stat(candidate)
		if err == nil && info.Mode().IsRegular() && info.Mode().Perm()&0o111 != 0 {
			return candidate
		}
	}
	return ""
}

type callerCommandFailure struct {
	binary, command, stderr string
}

func (err *callerCommandFailure) Error() string {
	return fmt.Sprintf("%s command failed: %s\nstderr: %s", err.binary, err.command, strings.TrimSpace(err.stderr))
}

func runCallerCommand(binary string, args ...string) (string, error) {
	path := findCallerBinary(binary)
	if path == "" {
		return "", fmt.Errorf("%s binary not found: %s", binary, callerSystemError(syscall.ENOENT))
	}
	cmd := exec.Command(path, args...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	output, err := cmd.Output()
	if err == nil {
		return strings.ToValidUTF8(string(output), "\uFFFD"), nil
	}
	command := binary + " " + strings.Join(args, " ")
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) {
		return "", &callerCommandFailure{binary: binary, command: command, stderr: strings.ToValidUTF8(stderr.String(), "\uFFFD")}
	}
	if errors.Is(err, fs.ErrNotExist) {
		return "", fmt.Errorf("%s binary not found: %s", binary, callerSystemError(err))
	}
	return "", fmt.Errorf("%s command was not started: %s: %s", binary, callerSystemError(err), command)
}

func callerSystemError(err error) string {
	var errno syscall.Errno
	if !errors.As(err, &errno) {
		return err.Error()
	}
	message := errno.Error()
	return fmt.Sprintf("%s%s (os error %d)", strings.ToUpper(message[:1]), message[1:], errno)
}
