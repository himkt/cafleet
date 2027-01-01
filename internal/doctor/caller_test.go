package doctor

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

const callerLaunchAdvice = "; start cafleet launch from the intended Director pane"

func TestCallerChecksRejectUnavailableEnvironment(t *testing.T) {
	for _, tc := range []struct {
		name string
		env  map[string]string
		want string
	}{
		{"empty", nil, "no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session"},
		{"ambiguous", map[string]string{"TMUX": "/tmp/tmux,1,0", "HERDR_ENV": "1"}, "ambiguous multiplexer environment: both HERDR_ENV and TMUX are set; unset the one that does not belong to this session"},
		{"invalid UTF-8", map[string]string{"TMUX": "/tmp/tmux,1,0", "HERDR_PANE_ID": "\xff"}, "HERDR_PANE_ID is not valid UTF-8"},
		{"missing binary", map[string]string{"TMUX": "/tmp/tmux,1,0"}, "tmux binary not found on PATH"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			callerStubPath(t, tc.env)
			got := callerChecksWith(30, callerLookup(nil, nil), callerNamespace(false, nil))
			callerCheckRows(t, got, "error", tc.want, "info", "unavailable: the multiplexer is unavailable")
		})
	}
}

func TestCallerChecksStopAtNearestSharedServerBeforeMuxProbe(t *testing.T) {
	callerStubPath(t, map[string]string{"TMUX": "/tmp/tmux,1,0", "HERDR_ENV": "1"},
		callerStubCall{argv: []string{"tmux", "--unexpected"}, out: "unused"},
		callerStubCall{argv: []string{"herdr", "--unexpected"}, out: "unused"})
	ancestry := map[int]callerProcess{
		30: {ParentPID: 20, Argv: []string{"cafleet", "doctor"}},
		20: {ParentPID: 10, Argv: []string{"wrapper", "/bin/codex", "-c", "example=1", "app-server"}},
		10: {ParentPID: 1, Argv: []string{"codex", "app-server"}},
	}
	got := callerChecksWith(30, callerLookup(ancestry, nil), callerNamespace(false, nil))
	callerCheckRows(t, got,
		"info", "not checked: a shared codex app-server server (pid 20) supplies the caller environment",
		"warn", "cannot verify this session's pane: a shared codex app-server server (pid 20) runs this command, so its multiplexer environment can belong to another pane"+callerLaunchAdvice)
	callerCheckCommands(t)
}

func TestCallerChecksVerifyTmuxWithACommaInSocketPath(t *testing.T) {
	const socket = "/tmp/pane socket,a"
	process := callerTmuxRead(socket, "#{pane_id}|#{pane_pid}", "%3|20\n")
	context := callerTmuxRead(socket, "#{session_name}|#{window_id}|#{pane_id}", "main|@2|%3\n")
	callerStubPath(t, map[string]string{"TMUX": socket + ",10,0", "TMUX_PANE": "%3"}, process, context)
	ancestry := map[int]callerProcess{
		30: {ParentPID: 20, Argv: []string{"cafleet", "doctor"}},
		20: {ParentPID: 10, Argv: []string{"sh"}},
	}
	lookup := callerLookup(ancestry, map[int]error{10: errors.New("denied")})
	got := callerChecksWith(30, lookup, callerNamespace(false, nil))
	callerCheckRows(t, got, "ok", "tmux server="+socket, "ok", "TMUX_PANE=%3 session=main window=@2")
	callerCheckCommands(t, process, context)
}

func TestCallerChecksVerifyHerdrSessionPrecedence(t *testing.T) {
	const sessionList = `{"sessions":[{"name":"wrong","socket_path":"/tmp/wrong"},{"name":"resolved","socket_path":"/tmp/right"}]}`
	discover := callerStubCall{argv: []string{"herdr", "session", "list", "--json"}, out: sessionList}
	for _, tc := range []struct {
		name, session, socket, want string
		probe                       bool
	}{
		{"explicit session", "explicit", "/tmp/right", "explicit", false},
		{"matching socket", "", "/tmp/right", "resolved", true},
		{"unmatched socket", "", "/tmp/other", "default", true},
		{"default", "", "", "default", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			process := callerHerdrRead(tc.want, "process-info", `{"result":{"process_info":{"shell_pid":20}}}`)
			context := callerHerdrRead(tc.want, "current", `{"result":{"pane":{"pane_id":"pane-3","workspace_id":"workspace","tab_id":"tab-2"}}}`)
			callerStubPath(t, map[string]string{
				"HERDR_ENV": "1", "HERDR_SESSION": tc.session,
				"HERDR_SOCKET_PATH": tc.socket, "HERDR_PANE_ID": "pane-3",
			}, discover, process, context)
			ancestry := map[int]callerProcess{
				30: {ParentPID: 20, Argv: []string{"cafleet", "doctor"}},
				20: {ParentPID: 1, Argv: []string{"sh"}},
			}
			got := callerChecksWith(30, callerLookup(ancestry, nil), callerNamespace(false, nil))
			callerCheckRows(t, got, "ok", "herdr server="+tc.want, "ok", "HERDR_PANE_ID=pane-3 session=workspace window=tab-2")
			if tc.probe {
				callerCheckCommands(t, discover, process, context)
			} else {
				callerCheckCommands(t, process, context)
			}
		})
	}
}

func TestCallerChecksRefuseUnverifiedTmuxPane(t *testing.T) {
	const socket = "/tmp/caller"
	const prefix = "cannot verify that TMUX_PANE=%3 is this session's pane: "
	for _, tc := range []struct {
		name, reply, reason, status string
		parentMissing, nested       bool
		parentErr, namespaceErr     error
	}{
		{name: "missing before namespace error", reply: "|\n", reason: "the pane does not exist on the tmux server " + socket, status: "warn", namespaceErr: errors.New("namespace denied")},
		{name: "echoed different pane", reply: "%7|20\n", reason: "the pane does not exist on the tmux server " + socket, status: "warn"},
		{name: "nested before matching ancestor", reply: "%3|20\n", reason: "this command runs in a nested PID namespace", status: "warn", nested: true},
		{name: "not an ancestor", reply: "%3|99\n", reason: "the pane's process 99 is not an ancestor of this command", status: "warn"},
		{name: "stopped", reply: "%3|99\n", reason: "the process ancestry stopped at pid 20 before reaching pid 1", status: "warn", parentMissing: true},
		{name: "unreadable", reply: "%3|99\n", reason: "the process ancestry could not be read: denied", status: "warn", parentErr: errors.New("denied")},
		{name: "namespace observation failed", reply: "%3|20\n", reason: "namespace denied", status: "error", namespaceErr: errors.New("namespace denied")},
		{name: "invalid pane pid", reply: "%3|0\n", reason: "unexpected tmux display-message output: \"%3|0\\n\"", status: "error"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			process := callerTmuxRead(socket, "#{pane_id}|#{pane_pid}", tc.reply)
			callerStubPath(t, map[string]string{"TMUX": socket + ",10,0", "TMUX_PANE": "%3"}, process)
			ancestry := map[int]callerProcess{30: {ParentPID: 20, Argv: []string{"cafleet", "doctor"}}}
			if !tc.parentMissing {
				ancestry[20] = callerProcess{ParentPID: 1, Argv: []string{"sh"}}
			}
			got := callerChecksWith(30, callerLookup(ancestry, map[int]error{20: tc.parentErr}), callerNamespace(tc.nested, tc.namespaceErr))
			want := tc.reason
			if tc.status == "warn" {
				want = prefix + want + callerLaunchAdvice
			}
			callerCheckRows(t, got, "ok", "tmux server="+socket, tc.status, want)
			callerCheckCommands(t, process)
		})
	}
}

func TestCallerChecksDistinguishUnsetPaneFromLostContext(t *testing.T) {
	const socket = "/tmp/caller"
	t.Run("unset", func(t *testing.T) {
		callerStubPath(t, map[string]string{"TMUX": socket + ",10,0"},
			callerStubCall{argv: []string{"tmux", "--unexpected"}, out: "unused"})
		got := callerChecksWith(30, callerLookup(nil, nil), callerNamespace(false, nil))
		callerCheckRows(t, got, "ok", "tmux server="+socket, "warn",
			"cannot identify its tmux pane because TMUX_PANE is not set"+callerLaunchAdvice)
		callerCheckCommands(t)
	})
	t.Run("lost context after ancestry match", func(t *testing.T) {
		process := callerTmuxRead(socket, "#{pane_id}|#{pane_pid}", "%3|30\n")
		context := callerTmuxRead(socket, "#{session_name}|#{window_id}|#{pane_id}", "||\n")
		callerStubPath(t, map[string]string{"TMUX": socket + ",10,0", "TMUX_PANE": "%3"}, process, context)
		ancestry := map[int]callerProcess{30: {ParentPID: 1, Argv: []string{"cafleet", "doctor"}}}
		got := callerChecksWith(30, callerLookup(ancestry, nil), callerNamespace(false, nil))
		callerCheckRows(t, got, "ok", "tmux server="+socket, "error", "pane %3 was not found on the tmux server "+socket)
		callerCheckCommands(t, process, context)
	})
}

func TestCallerChecksKeepHerdrProbeFailures(t *testing.T) {
	for _, tc := range []struct {
		name, output, stderr, status, want string
	}{
		{"pane missing", "", `{"error":{"code":"pane_not_found"}}`, "warn",
			"cannot verify that HERDR_PANE_ID=pane-3 is this session's pane: the pane does not exist on the herdr server default" + callerLaunchAdvice},
		{"invalid envelope", `{"result":[]}`, "", "error", `herdr output missing 'result' object: "{\"result\":[]}"`},
		{"command failure", "", "failed reading pane\n", "error",
			"herdr command failed: herdr --session default pane process-info --pane pane-3\nstderr: failed reading pane"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			process := callerHerdrRead("default", "process-info", tc.output)
			process.stderr = tc.stderr
			callerStubPath(t, map[string]string{"HERDR_ENV": "1", "HERDR_PANE_ID": "pane-3"}, process)
			got := callerChecksWith(30, callerLookup(nil, nil), callerNamespace(false, nil))
			callerCheckRows(t, got, "ok", "herdr server=default", tc.status, tc.want)
			callerCheckCommands(t, process)
		})
	}
}

type callerStubCall struct {
	argv   []string
	out    string
	stderr string
}

func callerTmuxRead(socket, format, reply string) callerStubCall {
	return callerStubCall{argv: []string{"tmux", "-S", socket, "display-message", "-p", "-t", "%3", format}, out: reply}
}

func callerHerdrRead(session, action, reply string) callerStubCall {
	return callerStubCall{argv: []string{"herdr", "--session", session, "pane", action, "--pane", "pane-3"}, out: reply}
}

func callerStubPath(t *testing.T, env map[string]string, calls ...callerStubCall) {
	t.Helper()
	dir := t.TempDir()
	t.Setenv("PATH", dir)
	log := filepath.Join(dir, "commands")
	t.Setenv("CAFLEET_CALLER_TEST_COMMANDS", log)
	if err := os.WriteFile(log, nil, 0600); err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"TMUX", "TMUX_PANE", "HERDR_ENV", "HERDR_SESSION", "HERDR_SOCKET_PATH", "HERDR_PANE_ID"} {
		t.Setenv(key, env[key])
	}
	const start = `#!/bin/sh
line=$(printf '%s\t' "${0##*/}" "$@")
printf '%s\n' "$line" >> "$CAFLEET_CALLER_TEST_COMMANDS"
case "$line" in
`
	quote := func(value string) string {
		return "'" + strings.ReplaceAll(value, "'", "'\"'\"'") + "'"
	}
	scripts := make(map[string]string)
	for _, call := range calls {
		binary := call.argv[0]
		if scripts[binary] == "" {
			scripts[binary] = start
		}
		body := "printf '%s' " + quote(call.out)
		if call.stderr != "" {
			body += "; printf '%s' " + quote(call.stderr) + " >&2; exit 1"
		}
		scripts[binary] += quote(strings.Join(call.argv, "\t")+"\t") + ") " + body + ";;\n"
	}
	for binary, script := range scripts {
		script += "*) printf 'unexpected argv: %s\\n' \"$line\" >&2; exit 2;;\nesac\n"
		if err := os.WriteFile(filepath.Join(dir, binary), []byte(script), 0700); err != nil {
			t.Fatal(err)
		}
	}
}

func callerLookup(entries map[int]callerProcess, failures map[int]error) func(int) (*callerProcess, error) {
	return func(pid int) (*callerProcess, error) {
		if err := failures[pid]; err != nil {
			return nil, err
		}
		entry, found := entries[pid]
		if !found {
			return nil, nil
		}
		return &entry, nil
	}
}

func callerNamespace(nested bool, err error) func() (bool, error) {
	return func() (bool, error) { return nested, err }
}

func callerCheckRows(t *testing.T, got []Check, muxStatus, muxDetail, paneStatus, paneDetail string) {
	t.Helper()
	want := []Check{
		{Name: "multiplexer", Status: muxStatus, Detail: muxDetail},
		{Name: "multiplexer.caller_pane", Status: paneStatus, Detail: paneDetail},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("checks = %#v; want %#v", got, want)
	}
}

func callerCheckCommands(t *testing.T, calls ...callerStubCall) {
	t.Helper()
	got, err := os.ReadFile(os.Getenv("CAFLEET_CALLER_TEST_COMMANDS"))
	if err != nil {
		t.Fatal(err)
	}
	var want strings.Builder
	for _, call := range calls {
		want.WriteString(strings.Join(call.argv, "\t") + "\t\n")
	}
	if string(got) != want.String() {
		t.Fatalf("multiplexer argv log = %q; want %q", got, want.String())
	}
}
