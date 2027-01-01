package doctor

import (
	"slices"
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
			t.Setenv("PATH", t.TempDir())
			for _, key := range []string{"TMUX", "TMUX_PANE", "HERDR_ENV", "HERDR_SESSION", "HERDR_SOCKET_PATH", "HERDR_PANE_ID"} {
				t.Setenv(key, tc.env[key])
			}
			got := callerChecksWith(30, callerLookup(nil, nil), callerNamespace(false, nil))
			callerCheckRows(t, got, "error", tc.want, "info", "unavailable: the multiplexer is unavailable")
		})
	}
}

func TestCallerChecksStopAtNearestSharedServerBeforeMuxProbe(t *testing.T) {
	ancestry := map[int]callerProcess{
		30: {ParentPID: 20, Argv: []string{"cafleet", "doctor"}},
		20: {ParentPID: 10, Argv: []string{"wrapper", "/bin/codex", "-c", "example=1", "app-server"}},
		10: {ParentPID: 1, Argv: []string{"codex", "app-server"}},
	}
	got := callerChecksWith(30, callerLookup(ancestry, nil), callerNamespace(false, nil))
	callerCheckRows(t, got,
		"info", "not checked: a shared codex app-server server (pid 20) supplies the caller environment",
		"warn", "cannot verify this session's pane: a shared codex app-server server (pid 20) runs this command, so its multiplexer environment can belong to another pane"+callerLaunchAdvice)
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
