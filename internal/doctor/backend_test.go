package doctor

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet"
)

func TestBackendChecksReportsOrderedInstalledAssets(t *testing.T) {
	f := newBackendCheckFixture(t)
	claude := filepath.Join(f.home, "custom claude")
	codex := filepath.Join(f.home, "custom codex")
	opencode := filepath.Join(f.home, "custom opencode")
	t.Setenv("CLAUDE_CONFIG_DIR", claude)
	t.Setenv("CODEX_HOME", codex)
	t.Setenv("OPENCODE_CONFIG_DIR", opencode)
	f.stub("claude", "printf '2.1.336 (Claude Code)\\n'")
	f.stub("codex", "printf 'codex-cli v0.177.3+build.7\\r\\n'; printf '%8192s\\n' ''")
	f.stub("opencode", "printf '2.4.5\\n'")
	for _, dir := range []string{filepath.Join(claude, "skills"), filepath.Join(codex, "skills"), f.openSkills()} {
		writeBackendSkills(t, dir)
	}
	plugins := f.writeOpenAssets(opencode)
	cafleetPreset := filepath.Join(opencode, "agents", "cafleet.md")
	defaultPreset := filepath.Join(opencode, "agents", "cafleet-ask.md")
	writeBackendCheckFile(t, cafleetPreset, "operator-edited preset\n", 0o600)
	writeBackendCheckFile(t, defaultPreset, "operator-edited ask preset\n", 0o600)
	writeBackendCheckFile(t, filepath.Join(opencode, "plugins", "cafleet.executable"), "\n "+filepath.Join(f.bin, "opencode")+"\t\n", 0o600)
	want := []Check{
		{Name: "claude.configuration", Status: "ok", Detail: claude},
		{Name: "claude.executable", Status: "ok", Detail: "claude is on PATH"},
		{Name: "claude.version", Status: "warn", Detail: "2.1.336 is below the Director PTY minimum of 2.1.337"},
		{Name: "claude.skills", Status: "ok", Detail: filepath.Join(claude, "skills")},
		{Name: "codex.configuration", Status: "ok", Detail: codex},
		{Name: "codex.executable", Status: "ok", Detail: "codex is on PATH"},
		{Name: "codex.version", Status: "ok", Detail: "0.177.3+build.7 supports Director PTY delivery"},
		{Name: "codex.skills", Status: "ok", Detail: filepath.Join(codex, "skills")},
		{Name: "opencode.configuration", Status: "ok", Detail: opencode},
		{Name: "opencode.executable", Status: "ok", Detail: "opencode is on PATH"},
		{Name: "opencode.version", Status: "ok", Detail: "2.4.5 supports Director PTY delivery"},
		{Name: "opencode.preset.cafleet", Status: "ok", Detail: cafleetPreset},
		{Name: "opencode.preset", Status: "ok", Detail: defaultPreset},
		{Name: "opencode.extension", Status: "ok", Detail: strings.Join(plugins, ", ")},
		{Name: "opencode.skills", Status: "ok", Detail: f.openSkills()},
	}
	if got := BackendChecks(); !slices.Equal(got, want) {
		t.Fatalf("backend rows =\n%+v\nwant\n%+v", got, want)
	}
}

func TestBackendChecksExplainsUnavailableAssetChecks(t *testing.T) {
	f := newBackendCheckFixture(t)
	f.stub("claude", "printf 'v2.1.337\\n'")
	t.Setenv("CLAUDE_CONFIG_DIR", "relative\nconfig")
	t.Setenv("OPENCODE_CONFIG_DIR", "\xff")
	const invalidClaude = "CLAUDE_CONFIG_DIR must be an absolute path (got 'relative\nconfig')"
	const invalidOpenCode = "OPENCODE_CONFIG_DIR is not valid UTF-8"
	got := BackendChecks()
	assertBackendRow(t, got, "claude.configuration", "error", invalidClaude)
	assertBackendRow(t, got, "claude.version", "ok", "2.1.337 supports Director PTY delivery")
	assertBackendRow(t, got, "claude.skills", "info", "unavailable: configuration failed: "+invalidClaude)
	assertBackendRow(t, got, "codex.executable", "info", "codex is optional and absent from PATH")
	assertBackendRow(t, got, "codex.version", "info", "unavailable: executable is absent")
	assertBackendRow(t, got, "codex.skills", "info", "unavailable: executable is absent")
	assertBackendRow(t, got, "opencode.configuration", "error", invalidOpenCode)
	for _, row := range []string{"opencode.preset.cafleet", "opencode.preset", "opencode.extension", "opencode.skills"} {
		assertBackendRow(t, got, row, "info", "unavailable: configuration failed: "+invalidOpenCode)
	}

	if err := os.Unsetenv("HOME"); err != nil {
		t.Fatal(err)
	}
	got = BackendChecks()
	assertBackendRow(t, got, "claude.configuration", "error", "HOME is not set")
	assertBackendRow(t, got, "claude.version", "ok", "2.1.337 supports Director PTY delivery")
	assertBackendRow(t, got, "opencode.extension", "info", "unavailable: configuration failed: HOME is not set")
}

func TestBackendChecksUsesFirstExecutableRegularFileInAbsolutePATH(t *testing.T) {
	f := newBackendCheckFixture(t)
	t.Chdir(f.home)
	relative := filepath.Join(f.home, "relative")
	unusable := filepath.Join(f.home, "unusable")
	final := filepath.Join(f.home, "final")
	writeBackendStub(t, filepath.Join(relative, "claude"), "printf '1.0.0\\n'")
	writeBackendCheckFile(t, filepath.Join(unusable, "claude"), "ordinary file\n", 0o600)
	if err := os.MkdirAll(filepath.Join(unusable, "codex"), 0o755); err != nil {
		t.Fatal(err)
	}
	selected := f.stub("version-probe", "printf '2.1.337\\n'")
	if err := os.Symlink(selected, filepath.Join(f.bin, "claude")); err != nil {
		t.Fatal(err)
	}
	writeBackendStub(t, filepath.Join(final, "claude"), "printf '2.1.999\\n'")
	writeBackendStub(t, filepath.Join(f.home, "codex"), "printf '0.177.3\\n'")
	t.Setenv("PATH", strings.Join([]string{"relative", "", filepath.Join(f.home, "non-UTF8-\xff"), unusable, f.bin, final}, string(os.PathListSeparator)))
	got := BackendChecks()
	assertBackendRow(t, got, "claude.version", "ok", "2.1.337 supports Director PTY delivery")
	assertBackendRow(t, got, "codex.executable", "info", "codex is optional and absent from PATH")
}

func TestBackendChecksValidatesFirstVersionLineAndProbeStatus(t *testing.T) {
	for _, test := range []struct{ name, body, diagnostic string }{
		{"first stderr line", "printf '2.1.337\\n'; printf 'first cause\\r\\nsecond cause\\n' >&2; exit 7", "exited with exit status: 7: first cause"},
		{"blank first stderr line", "printf '  \\nsecond cause\\n' >&2; exit 8", "exited with exit status: 8"},
		{"ambiguous", "printf 'v2.1.337 2.1.338\\n'", "printed several version tokens"},
		{"no output", "exit 0", "printed no output"},
		{"version appears on second line", "printf 'Claude Code\\n2.1.337\\n'", "printed no version token"},
		{"non-UTF-8 stdout after a valid token", "printf '2.1.337\\n\\377'", "printed non-UTF-8 output"},
		{"not SemVer", "printf 'vv2.1.337 2.1 02.1.337 2.1.337-01\\n'", "printed no version token"},
		{"version beyond retained bytes", "printf '%4096s2.1.337\\n' ''", "printed no version token"},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newBackendCheckFixture(t)
			f.stub("claude", test.body)
			assertBackendRow(t, BackendChecks(), "claude.version", "warn", "claude --version "+test.diagnostic+" (minimum Director version: 2.1.337)")
		})
	}
	t.Run("prerelease comparison", func(t *testing.T) {
		f := newBackendCheckFixture(t)
		f.stub("claude", "printf '2.1.337-rc.10\\n'")
		f.stub("codex", "printf '0.178.0-rc.1\\n'")
		f.stub("opencode", "printf '2.4.4+ahead\\n'")
		got := BackendChecks()
		assertBackendRow(t, got, "claude.version", "warn", "2.1.337-rc.10 is below the Director PTY minimum of 2.1.337")
		assertBackendRow(t, got, "codex.version", "ok", "0.178.0-rc.1 supports Director PTY delivery")
		assertBackendRow(t, got, "opencode.version", "warn", "2.4.4+ahead is below the Director PTY minimum of 2.4.5")
	})
	t.Run("unstartable binary", func(t *testing.T) {
		f := newBackendCheckFixture(t)
		path := filepath.Join(f.bin, "claude")
		writeBackendCheckFile(t, path, "#!"+filepath.Join(f.home, "missing-interpreter")+"\n", 0o700)
		assertBackendRow(t, BackendChecks(), "claude.version", "warn", fmt.Sprintf("claude --version could not start: No such file or directory (os error %d) (minimum Director version: 2.1.337)", syscall.ENOENT))
	})
}

func TestBackendChecksBoundsVersionProbesAndReapsChild(t *testing.T) {
	f := newBackendCheckFixture(t)
	pidFile := filepath.Join(f.home, "probe.pid")
	t.Setenv("CAFLEET_TEST_DOCTOR_PROBE_PID", pidFile)
	f.stub("claude", "printf '%s\\n' \"$$\" > \"$CAFLEET_TEST_DOCTOR_PROBE_PID\"\nexec /bin/sleep 6")
	f.stub("codex", "/bin/sleep 4 &\nprintf '0.177.3\\n'")
	start := time.Now()
	got := BackendChecks()
	if elapsed := time.Since(start); elapsed >= 3500*time.Millisecond {
		t.Fatalf("backend version probes took %s; want concurrent two-second deadlines", elapsed)
	}
	assertBackendRow(t, got, "claude.version", "warn", "claude --version did not finish within its deadline (minimum Director version: 2.1.337)")
	assertBackendRow(t, got, "codex.version", "warn", "codex --version output did not close within its deadline (minimum Director version: 0.177.3)")
	data, err := os.ReadFile(pidFile)
	if err != nil {
		t.Fatal(err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(data)))
	if err != nil || pid <= 0 {
		t.Fatalf("invalid probe PID %q: %v", data, err)
	}
	if err := syscall.Kill(pid, 0); err != syscall.ESRCH {
		t.Fatalf("timed-out probe PID %d was still present: %v", pid, err)
	}
}

func TestBackendChecksReportsFirstDamagedSkill(t *testing.T) {
	f := newBackendCheckFixture(t)
	f.stub("claude", "printf '2.1.337\\n'")
	skills := filepath.Join(f.home, ".claude", "skills")
	const hint = "; run 'cafleet setup --coding-agent claude'"
	assertBackendRow(t, BackendChecks(), "claude.skills", "warn", "skills not installed at "+skills+hint)
	writeBackendSkills(t, skills)
	keys := orderedBackendAssetKeys(cafleet.Skills, "")
	first := filepath.Join(skills, filepath.FromSlash(keys[0]))
	second := filepath.Join(skills, filepath.FromSlash(keys[1]))
	writeBackendCheckFile(t, second, "locally damaged", 0o600)
	if err := os.Remove(first); err != nil {
		t.Fatal(err)
	}
	assertBackendRow(t, BackendChecks(), "claude.skills", "error", first+": "+backendMissingFile()+hint)
	writeBackendCheckFile(t, first, cafleet.Skills[keys[0]], 0o600)
	assertBackendRow(t, BackendChecks(), "claude.skills", "error", second+": differs from the embedded copy"+hint)
}

func TestBackendChecksReportsOpenCodePresetAndExtensionFailures(t *testing.T) {
	f := newBackendCheckFixture(t)
	base := filepath.Join(f.home, ".config", "opencode")
	native := f.stub("opencode", "printf '2.4.5\\n'")
	plugins := f.writeOpenAssets(base)
	plugin := plugins[0]
	preset := filepath.Join(base, "agents", "cafleet-ask.md")
	writeBackendCheckFile(t, filepath.Join(base, "agents", "cafleet.md"), "readable preset\n", 0o600)
	if err := os.MkdirAll(preset, 0o755); err != nil {
		t.Fatal(err)
	}
	record := filepath.Join(base, "plugins", "cafleet.executable")
	const hint = "; run 'cafleet setup --coding-agent opencode'"
	writeBackendCheckFile(t, plugin, "different plugin bytes\n", 0o600)
	got := BackendChecks()
	assertBackendRow(t, got, "opencode.preset", "error", fmt.Sprintf("%s: Is a directory (os error %d)", preset, syscall.EISDIR)+hint)
	assertBackendRow(t, got, "opencode.extension", "error", plugin+": differs from the embedded copy"+hint)
	f.writeOpenAssets(base)
	assertBackendRow(t, BackendChecks(), "opencode.extension", "error", record+": "+backendMissingFile()+hint)
	for _, test := range []struct{ name, contents, diagnostic string }{
		{"empty record", " \r\n", "the record is empty"},
		{"invalid UTF-8 record", "\xff", "stream did not contain valid UTF-8"},
		{"missing target", filepath.Join(f.home, "no cafleet"), filepath.Join(f.home, "no cafleet") + ": " + backendMissingFile()},
		{"directory target", f.bin, f.bin + " is not an executable file"},
		{"target without executable bits", plugin, plugin + " is not an executable file"},
	} {
		t.Run(test.name, func(t *testing.T) {
			writeBackendCheckFile(t, record, test.contents, 0o600)
			assertBackendRow(t, BackendChecks(), "opencode.extension", "error", record+": "+test.diagnostic+hint)
		})
	}
	writeBackendCheckFile(t, record, native+"\n", 0o600)
	assertBackendRow(t, BackendChecks(), "opencode.extension", "ok", strings.Join(plugins, ", "))
}

type backendCheckFixture struct {
	t         *testing.T
	home, bin string
}

func newBackendCheckFixture(t *testing.T) backendCheckFixture {
	t.Helper()
	home := t.TempDir()
	bin := filepath.Join(home, "bin")
	if err := os.Mkdir(bin, 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", home)
	t.Setenv("PATH", bin)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, "unused-xdg"))
	for _, key := range []string{"CLAUDE_CONFIG_DIR", "CODEX_HOME", "OPENCODE_CONFIG_DIR"} {
		t.Setenv(key, "")
		if err := os.Unsetenv(key); err != nil {
			t.Fatal(err)
		}
	}
	return backendCheckFixture{t: t, home: home, bin: bin}
}

func (f backendCheckFixture) stub(agent, body string) string {
	f.t.Helper()
	path := filepath.Join(f.bin, agent)
	writeBackendStub(f.t, path, body)
	return path
}

func (f backendCheckFixture) openSkills() string {
	return filepath.Join(f.home, ".config", "opencode", "skills")
}

func (f backendCheckFixture) writeOpenAssets(base string) []string {
	f.t.Helper()
	const prefix = "opencode/"
	keys := orderedBackendAssetKeys(cafleet.Extensions, prefix)
	paths := make([]string, 0, len(keys))
	for _, key := range keys {
		relative := strings.TrimPrefix(key, prefix)
		path := filepath.Join(base, "plugins", filepath.FromSlash(relative))
		writeBackendCheckFile(f.t, path, cafleet.Extensions[key], 0o600)
		paths = append(paths, path)
	}
	return paths
}

func writeBackendSkills(t *testing.T, dir string) {
	t.Helper()
	for key, bytes := range cafleet.Skills {
		writeBackendCheckFile(t, filepath.Join(dir, filepath.FromSlash(key)), bytes, 0o600)
	}
}

func orderedBackendAssetKeys(assets map[string]string, prefix string) []string {
	var keys []string
	for key := range assets {
		if strings.HasPrefix(key, prefix) {
			keys = append(keys, key)
		}
	}
	slices.Sort(keys)
	return keys
}

func writeBackendStub(t *testing.T, path, body string) {
	t.Helper()
	const requireVersion = "#!/bin/sh\n[ \"$#\" -eq 1 ] && [ \"$1\" = --version ] || exit 97\n"
	writeBackendCheckFile(t, path, requireVersion+body+"\n", 0o700)
}

func writeBackendCheckFile(t *testing.T, path, contents string, mode os.FileMode) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(contents), mode); err != nil {
		t.Fatal(err)
	}
}

func assertBackendRow(t *testing.T, rows []Check, name, status, detail string) {
	t.Helper()
	want := Check{Name: name, Status: status, Detail: detail}
	count := 0
	for _, row := range rows {
		if row.Name == name {
			count++
			if row != want {
				t.Fatalf("backend row = %+v; want %+v", row, want)
			}
		}
	}
	if count != 1 {
		t.Fatalf("found %d checks for %s: %+v", count, name, rows)
	}
}

func backendMissingFile() string {
	return fmt.Sprintf("No such file or directory (os error %d)", syscall.ENOENT)
}
