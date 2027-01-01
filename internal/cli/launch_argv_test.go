package cli

import (
	"os"
	"path/filepath"
	"slices"
	"testing"
)

func TestIsLaunchArgvMatchesOriginalTokenBoundaries(t *testing.T) {
	t.Setenv("HOME", "unusable-relative-home")
	for _, tc := range []struct {
		name    string
		argv    []string
		launch  bool
		invalid bool
	}{
		{"renamed executable", []string{"/opt/My Tools/cafleet renamed", "launch", "--", "native"}, true, false},
		{"literal native arguments", []string{"cafleet", "launch", "--database-url", "sqlite:////tmp/test db", "--", "./a wrapper", "", "--", "--database-url", "native value", `$x; * | & "quoted"`, "日本語"}, true, false},
		{"option-like child command", []string{"cafleet", "launch", "--", "--help"}, true, false},
		{"separator as native command", []string{"cafleet", "launch", "--", "--"}, true, false},
		{"empty native command token", []string{"cafleet", "launch", "--", ""}, true, false},
		{"global URL before subcommand", []string{"cafleet", "--database-url", "launch", "launch", "--", "native"}, true, false},
		{"one global URL per level", []string{"cafleet", "--database-url=root", "launch", "--database-url=leaf", "--", "native"}, true, false},
		{"empty explicit URL is still syntax", []string{"cafleet", "launch", "--database-url=", "--", "native"}, true, false},
		{"valid non-launch command", []string{"cafleet", "--database-url", "launch", "doctor"}, false, false},
		{"launch in unrelated positional slot", []string{"cafleet", "internal-lookup", "launch"}, false, false},
		{"nested URL option", []string{"cafleet", "fleet", "--database-url", "group", "list", "--database-url", "leaf"}, false, false},
		{"missing argv", nil, false, true},
		{"missing subcommand", []string{"cafleet"}, false, true},
		{"argv zero is not a subcommand", []string{"launch", "--", "native"}, false, true},
		{"collapsed tokens", []string{"cafleet", "launch -- native"}, false, true},
		{"launch token consumed as URL", []string{"cafleet", "--database-url", "launch", "--", "native"}, false, true},
		{"global separator does not introduce launch", []string{"cafleet", "--", "launch", "--", "native"}, false, true},
		{"no native separator", []string{"cafleet", "launch", "native"}, false, true},
		{"no native command", []string{"cafleet", "launch", "--"}, false, true},
		{"unknown global flag", []string{"cafleet", "--malformed", "launch", "--", "native"}, false, true},
		{"unknown launch flag", []string{"cafleet", "launch", "--malformed", "--", "native"}, false, true},
		{"unknown non-launch flag", []string{"cafleet", "doctor", "--malformed"}, false, true},
		{"missing global URL value", []string{"cafleet", "launch", "--database-url", "--", "native"}, false, true},
		{"duplicate root URL despite leaf override", []string{"cafleet", "--database-url", "a", "--database-url=b", "launch", "--database-url", "leaf", "--", "native"}, false, true},
		{"duplicate leaf URL", []string{"cafleet", "launch", "--database-url", "a", "--database-url=b", "--", "native"}, false, true},
		{"root version takes display path", []string{"cafleet", "--version"}, false, true},
		{"launch help takes display path", []string{"cafleet", "launch", "--help"}, false, true},
		{"invalid UTF-8 URL", []string{"cafleet", "--database-url", "bad\xff", "launch", "--", "native"}, false, true},
		{"invalid UTF-8 child token", []string{"cafleet", "launch", "--", "native", "bad\xff"}, false, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			before := slices.Clone(tc.argv)
			got, err := isLaunchArgv(tc.argv)
			if tc.invalid {
				if got || err == nil || err.Error() != "cannot identify ancestor CAFleet command" {
					t.Fatalf("isLaunchArgv(%q) = %t, %v, want the ancestor parse error", before, got, err)
				}
			} else if err != nil || got != tc.launch {
				t.Fatalf("isLaunchArgv(%q) = %t, %v, want %t, nil", before, got, err, tc.launch)
			}
			if !slices.Equal(tc.argv, before) {
				t.Fatalf("process argv changed to %q from %q", tc.argv, before)
			}
		})
	}
}

func TestIsLaunchArgvDoesNotDispatchOrResolveSettings(t *testing.T) {
	dir := t.TempDir()
	bin := filepath.Join(dir, "bin")
	if err := os.Mkdir(bin, 0o700); err != nil {
		t.Fatal(err)
	}
	trigger := filepath.Join(bin, "native")
	const script = "#!/bin/sh\nprintf 'executed\\n' > \"$CAFLEET_LAUNCH_ARGV_TEST_MARKER\"\n"
	if err := os.WriteFile(trigger, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	for name, value := range map[string]string{
		"HOME": filepath.Join(dir, "home"), "XDG_DATA_HOME": filepath.Join(dir, "data"),
		"CODEX_HOME": filepath.Join(dir, "codex"), "CLAUDE_CONFIG_DIR": filepath.Join(dir, "claude"),
		"CAFLEET_LOOKUP_DIR": filepath.Join(dir, "lookup"), "CAFLEET_LOOKUP_EXE": trigger,
		"PATH": bin, "TMUX": "invalid tmux environment", "HERDR_ENV": "invalid herdr environment",
		"CAFLEET_LAUNCH_ARGV_TEST_MARKER": filepath.Join(dir, "spawned"),
	} {
		t.Setenv(name, value)
	}
	database := "sqlite:///" + filepath.Join(dir, "db", "db.sqlite")
	for _, tc := range []struct {
		argv   []string
		launch bool
	}{
		{[]string{"cafleet", "launch", "--", trigger}, true},
		{[]string{"cafleet", "launch", "--database-url", "not a database URL", "--", "missing executable"}, true},
		{[]string{"cafleet", "setup", "--database-url", database, "--coding-agent", "codex"}, false},
		{[]string{"cafleet", "internal-lookup", "codex"}, false},
	} {
		got, err := isLaunchArgv(tc.argv)
		if err != nil || got != tc.launch {
			t.Fatalf("isLaunchArgv(%q) = %t, %v, want %t, nil", tc.argv, got, err, tc.launch)
		}
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, entry := range entries {
		names = append(names, entry.Name())
	}
	if !slices.Equal(names, []string{"bin"}) {
		t.Fatalf("argv detection created files or directories: %q", names)
	}
}
