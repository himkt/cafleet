package doctor

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/himkt/cafleet"
)

func TestReportOrdersChecksAndPreservesRustEscaping(t *testing.T) {
	home := doctorPrivateEnvironment(t)
	path := filepath.Join(home, "team<&>\nregistry\r\u2028.db")
	doctorInitializeDB(t, path)
	url := "sqlite:///" + path

	for _, badConfig := range []bool{false, true} {
		name := "warning succeeds"
		if badConfig {
			name = "error preserves full report"
		}
		t.Run(name, func(t *testing.T) {
			rows := []Check{
				{Name: "multiplexer", Status: "ok", Detail: "tmux server=cafleet-doctor-test"},
				{Name: "multiplexer.caller_pane", Status: "warn", Detail: "cannot identify its tmux pane because TMUX_PANE is not set; start cafleet launch from the intended Director pane"},
				{Name: "database", Status: "ok", Detail: "cafleet " + cafleet.Version + " at " + path},
			}
			var configError string
			if badConfig {
				t.Setenv("CLAUDE_CONFIG_DIR", "rel\nat\rive")
				configError = "CLAUDE_CONFIG_DIR must be an absolute path (got 'rel\nat\rive')"
			}
			rows = append(rows, doctorAbsentBackend("claude", filepath.Join(home, "claude"), configError, "skills")...)
			rows = append(rows, doctorAbsentBackend("codex", filepath.Join(home, "codex"), "", "skills")...)
			rows = append(rows, doctorAbsentBackend("opencode", filepath.Join(home, "opencode"), "", "preset.cafleet", "preset", "extension", "skills")...)

			text := make([]string, 0, len(rows))
			jsonRows := make([]string, 0, len(rows))
			textEscape := strings.NewReplacer("\n", `\n`, "\r", `\r`)
			jsonEscape := strings.NewReplacer(`\`, `\\`, `"`, `\"`, "\n", `\n`, "\r", `\r`)
			for _, row := range rows {
				text = append(text, fmt.Sprintf("%s %s: %s", row.Status, row.Name, textEscape.Replace(row.Detail)))
				jsonRows = append(jsonRows, fmt.Sprintf(`{"name":"%s","status":"%s","detail":"%s"}`, row.Name, row.Status, jsonEscape.Replace(row.Detail)))
			}
			for _, tc := range []struct {
				name string
				json bool
				want string
			}{
				{"text", false, strings.Join(text, "\n")},
				{"JSON", true, "[" + strings.Join(jsonRows, ",") + "]"},
			} {
				t.Run(tc.name, func(t *testing.T) {
					line, err := Report(url, true, tc.json)
					doctorAssertError(t, err, badConfig)
					if line != tc.want {
						t.Fatalf("report got %q\nwant %q", line, tc.want)
					}
				})
			}
		})
	}
}

func doctorAbsentBackend(name, base, configError string, assetChecks ...string) []Check {
	const absent = "unavailable: executable is absent"
	configuration := Check{Name: name + ".configuration", Status: "ok", Detail: base}
	assetDetail := absent
	if configError != "" {
		configuration.Status, configuration.Detail = "error", configError
		assetDetail = "unavailable: configuration failed: " + configError
	}
	rows := []Check{
		configuration,
		{Name: name + ".executable", Status: "info", Detail: name + " is optional and absent from PATH"},
		{Name: name + ".version", Status: "info", Detail: absent},
	}
	for _, asset := range assetChecks {
		rows = append(rows, Check{Name: name + "." + asset, Status: "info", Detail: assetDetail})
	}
	return rows
}

func doctorPrivateEnvironment(t *testing.T) string {
	t.Helper()
	home := t.TempDir()
	bin := filepath.Join(home, "bin")
	if err := os.Mkdir(bin, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(bin, "tmux"), []byte("#!/bin/sh\nexit 99\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"TMUX_PANE", "HERDR_ENV", "HERDR_PANE_ID", "HERDR_SESSION", "HERDR_SOCKET_PATH"} {
		t.Setenv(key, "")
		if err := os.Unsetenv(key); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("HOME", home)
	t.Setenv("PATH", bin)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, "xdg"))
	t.Setenv("XDG_RUNTIME_DIR", filepath.Join(home, "runtime"))
	t.Setenv("TMUX", "cafleet-doctor-test,1,0")
	t.Setenv("CLAUDE_CONFIG_DIR", filepath.Join(home, "claude"))
	t.Setenv("CODEX_HOME", filepath.Join(home, "codex"))
	t.Setenv("OPENCODE_CONFIG_DIR", filepath.Join(home, "opencode"))
	return home
}

func doctorAssertError(t *testing.T, err error, wantError bool) {
	t.Helper()
	if !wantError && err != nil {
		t.Fatalf("doctor report returned %v", err)
	}
	if wantError && (err == nil || err.Error() != "doctor found errors") {
		t.Fatalf("doctor report returned %v, want doctor found errors", err)
	}
}
