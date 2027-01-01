package install

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"syscall"
	"testing"

	"github.com/himkt/cafleet"
)

func TestAgentPaths(t *testing.T) {
	home, _ := installFixture(t)
	claude, codex, opencode := filepath.Join(home, "claude config"), filepath.Join(home, "codex config"), filepath.Join(home, "opencode config")
	for _, test := range []struct {
		agent, env, override string
		defaults, resolved   Paths
	}{
		{
			agent: "claude", env: "CLAUDE_CONFIG_DIR", override: claude,
			defaults: Paths{SkillsDir: filepath.Join(home, ".claude", "skills")},
			resolved: Paths{SkillsDir: filepath.Join(claude, "skills")},
		},
		{
			agent: "codex", env: "CODEX_HOME", override: codex,
			defaults: Paths{SkillsDir: filepath.Join(home, ".codex", "skills"), Presets: []PresetPath{{Source: "codex/cafleet.rules", Target: filepath.Join(home, ".codex", "rules", "cafleet.rules")}}},
			resolved: Paths{SkillsDir: filepath.Join(codex, "skills"), Presets: []PresetPath{{Source: "codex/cafleet.rules", Target: filepath.Join(codex, "rules", "cafleet.rules")}}},
		},
		{
			agent: "opencode", env: "OPENCODE_CONFIG_DIR", override: opencode,
			defaults: expectedOpenCodePaths(home, filepath.Join(home, ".config", "opencode")),
			resolved: expectedOpenCodePaths(home, opencode),
		},
	} {
		t.Run(test.agent, func(t *testing.T) {
			if got, err := AgentPaths(home, test.agent); err != nil || !equalInstallPaths(got, test.defaults) {
				t.Fatalf("default paths = %+v, %v; want %+v", got, err, test.defaults)
			}
			t.Setenv(test.env, test.override)
			if got, err := AgentPaths(home, test.agent); err != nil || !equalInstallPaths(got, test.resolved) {
				t.Fatalf("overridden paths = %+v, %v; want %+v", got, err, test.resolved)
			}
			assertInstallAbsent(t, test.override)
			assertInstallAbsent(t, test.defaults.SkillsDir)
		})
	}
}

func TestSelectedInstallsAssetsInBackendOrderAndReplacesOwnedTargets(t *testing.T) {
	home, exe := installFixture(t)
	operator := filepath.Join(home, "operator")
	keep := filepath.Join(operator, "keep.txt")
	writeInstallFixture(t, keep, "preserve outside target\n")
	claudeBase := filepath.Join(home, ".claude")
	codexBase := filepath.Join(home, "custom codex")
	openBase := filepath.Join(home, "custom opencode")
	openPaths := expectedOpenCodePaths(home, openBase)
	t.Setenv("CODEX_HOME", codexBase)
	t.Setenv("OPENCODE_CONFIG_DIR", openBase)

	for _, link := range []struct{ target, path string }{
		{operator, filepath.Join(openPaths.SkillsDir, "cafleet")},
		{keep, filepath.Join(codexBase, "rules", "cafleet.rules")},
		{keep, filepath.Join(openPaths.Extension.Dir, openPaths.Extension.Record)},
	} {
		mkdirInstall(t, filepath.Dir(link.path))
		if err := os.Symlink(link.target, link.path); err != nil {
			t.Fatal(err)
		}
	}
	operatorSkill := filepath.Join(openPaths.SkillsDir, "operator/SKILL.md")
	operatorPlugin := filepath.Join(openPaths.Extension.Dir, "operator.ts")
	staleSkill := filepath.Join(claudeBase, "skills", "cafleet", "stale.txt")
	pluginDirectory := filepath.Join(openPaths.Extension.Dir, "cafleet.ts")
	for _, path := range []string{operatorSkill, operatorPlugin, staleSkill, filepath.Join(pluginDirectory, "stale.txt")} {
		writeInstallFixture(t, path, "preexisting content")
	}

	var out strings.Builder
	if err := Selected(home, exe, nil, &out); err != nil {
		t.Fatal(err)
	}
	want := installSkillLine("claude", filepath.Join(claudeBase, "skills")) +
		installSkillLine("codex", filepath.Join(codexBase, "skills")) +
		installLine("codex", "preset", filepath.Join(codexBase, "rules", "cafleet.rules")) +
		openCodeLines(openPaths, true)
	if out.String() != want {
		t.Fatalf("install output = %q; want %q", out.String(), want)
	}
	for _, path := range []string{filepath.Join(claudeBase, "skills"), filepath.Join(codexBase, "skills"), openPaths.SkillsDir} {
		assertInstalledSkills(t, path)
	}
	assertInstallFile(t, filepath.Join(codexBase, "rules", "cafleet.rules"), installAsset(t, cafleet.Presets, "codex/cafleet.rules"))
	assertOpenCodePresets(t, openPaths)
	assertOpenCodeExtension(t, openPaths, exe)
	assertInstallFile(t, keep, "preserve outside target\n")
	children, err := os.ReadDir(operator)
	if err != nil || len(children) != 1 {
		t.Fatalf("symlink target contents changed: %v, %v", children, err)
	}
	assertInstallFile(t, operatorSkill, "preexisting content")
	assertInstallFile(t, operatorPlugin, "preexisting content")
	assertInstallAbsent(t, staleSkill)
	assertInstallAbsent(t, filepath.Join(openPaths.SkillsDir, "cafleet", "keep.txt"))
	assertInstallAbsent(t, filepath.Join(openBase, "skills"))
	assertInstallAbsent(t, filepath.Join(home, ".codex"))
}

func TestSelectedStopsAtInvalidBackendAndSkipsUnselectedConfiguration(t *testing.T) {
	for _, test := range []struct{ value, diagnostic string }{
		{"relative-codex", "CODEX_HOME must be an absolute path (got 'relative-codex')"},
		{"\xff", "CODEX_HOME is not valid UTF-8"},
	} {
		t.Run(test.diagnostic, func(t *testing.T) {
			home, exe := installFixture(t)
			t.Setenv("CODEX_HOME", test.value)
			claudeSkills := filepath.Join(home, ".claude", "skills")
			openPaths := expectedOpenCodePaths(home, filepath.Join(home, ".config", "opencode"))
			var out strings.Builder
			err := Selected(home, exe, nil, &out)
			assertInstallError(t, err, test.diagnostic)
			if want := installSkillLine("claude", claudeSkills); out.String() != want {
				t.Fatalf("completed backend output = %q; want %q", out.String(), want)
			}
			assertInstalledSkills(t, claudeSkills)
			assertInstallAbsent(t, openPaths.SkillsDir)
			assertInstallAbsent(t, filepath.Join(home, ".codex"))

			out.Reset()
			stale := filepath.Join(claudeSkills, "cafleet", "SKILL.md")
			writeInstallFixture(t, stale, "obsolete")
			if err := Selected(home, exe, []string{"opencode", "claude", "opencode", "claude"}, &out); err != nil {
				t.Fatal(err)
			}
			if want := installSkillLine("claude", claudeSkills) + openCodeLines(openPaths, true); out.String() != want {
				t.Fatalf("selected retry output = %q; want %q", out.String(), want)
			}
			assertInstallFile(t, stale, installAsset(t, cafleet.Skills, "cafleet/SKILL.md"))
			assertOpenCodeExtension(t, openPaths, exe)
			assertInstallAbsent(t, filepath.Join(home, ".codex"))
		})
	}
}

func TestSelectedRetainsCompletedInstallationAfterFilesystemFailure(t *testing.T) {
	for _, boundary := range []string{"skills", "preset", "extension"} {
		t.Run(boundary, func(t *testing.T) {
			home, exe := installFixture(t)
			claude := filepath.Join(home, ".claude", "skills")
			codex := filepath.Join(home, ".codex")
			openPaths := expectedOpenCodePaths(home, filepath.Join(home, ".config", "opencode"))
			var agent, blocker, failedTarget, wantDiagnostic, wantOutput string
			switch boundary {
			case "skills":
				agent = "claude"
				blocker, failedTarget = claude, claude
				wantDiagnostic = fmt.Sprintf("Not a directory (os error %d)", syscall.ENOTDIR)
			case "preset":
				agent = "codex"
				blocker = filepath.Join(codex, "rules")
				failedTarget = filepath.Join(blocker, "cafleet.rules")
				wantDiagnostic = fmt.Sprintf("File exists (os error %d)", syscall.EEXIST)
				wantOutput = installSkillLine(agent, filepath.Join(codex, "skills"))
			case "extension":
				agent = "opencode"
				blocker = openPaths.Extension.Dir
				failedTarget = filepath.Join(blocker, openCodeExtensions()[0])
				wantDiagnostic = fmt.Sprintf("File exists (os error %d)", syscall.EEXIST)
				wantOutput = openCodeLines(openPaths, false)
			}
			writeInstallFixture(t, blocker, "operator data")
			var out strings.Builder
			err := Selected(home, exe, []string{agent}, &out)
			assertInstallError(t, err, fmt.Sprintf("failed to install %s into %s: %s", boundary, failedTarget, wantDiagnostic))
			if out.String() != wantOutput {
				t.Fatalf("partial output = %q; want %q", out.String(), wantOutput)
			}
			assertInstallFile(t, blocker, "operator data")
			switch boundary {
			case "preset":
				assertInstalledSkills(t, filepath.Join(codex, "skills"))
				assertInstallAbsent(t, filepath.Join(codex, "hooks.json"))
			case "extension":
				assertInstalledSkills(t, openPaths.SkillsDir)
				assertOpenCodePresets(t, openPaths)
			}
		})
	}
}

func TestSelectedHandlesOutputFailureAtTheCompletedStep(t *testing.T) {
	for _, test := range []struct {
		name  string
		cause error
	}{
		{"broken pipe", syscall.EPIPE},
		{"other write error", errors.New("output fixture failure")},
	} {
		t.Run(test.name, func(t *testing.T) {
			home, exe := installFixture(t)
			base := filepath.Join(home, ".codex")
			err := Selected(home, exe, []string{"codex"}, failingInstallOutput{test.cause})
			assertInstalledSkills(t, filepath.Join(base, "skills"))
			preset := filepath.Join(base, "rules", "cafleet.rules")
			if errors.Is(test.cause, syscall.EPIPE) {
				if err != nil {
					t.Fatal(err)
				}
				assertInstallFile(t, preset, installAsset(t, cafleet.Presets, "codex/cafleet.rules"))
				return
			}
			assertInstallError(t, err, "failed to write output: output fixture failure")
			assertInstallAbsent(t, preset)
			assertInstallAbsent(t, filepath.Join(base, "hooks.json"))
		})
	}
}

func TestOpenCodeRecordFailurePreservesPreviousValueAndInstalledExtension(t *testing.T) {
	for _, test := range []struct{ name, path, cause string }{
		{"invalid UTF-8", "bad-\xff", "the running cafleet path is not valid UTF-8"},
		{"carriage return", "bad\rname", "the running cafleet path cannot round-trip as a single-line executable record"},
		{"line feed", "bad\nname", "the running cafleet path cannot round-trip as a single-line executable record"},
		{"trailing space", "bad ", "the running cafleet path cannot round-trip as a single-line executable record"},
		{"trailing Unicode whitespace", "bad\u00a0", "the running cafleet path cannot round-trip as a single-line executable record"},
		{"trailing BOM", "bad\ufeff", "the running cafleet path cannot round-trip as a single-line executable record"},
	} {
		t.Run(test.name, func(t *testing.T) {
			home, exe := installFixture(t)
			paths := expectedOpenCodePaths(home, filepath.Join(home, ".config", "opencode"))
			record := filepath.Join(paths.Extension.Dir, paths.Extension.Record)
			prior := exe + "\n"
			writeInstallFixture(t, record, prior)
			var out strings.Builder
			err := installAgentWith("opencode", paths, filepath.Join(home, test.path), &out, writeInstallAsset, os.RemoveAll)
			assertInstallError(t, err, "failed to install extension into "+record+": "+test.cause)
			assertInstallFile(t, record, prior)
			assertOpenCodePresets(t, paths)
			assertOpenCodeExtension(t, paths, exe)
			if want := openCodeLines(paths, false); out.String() != want {
				t.Fatalf("output before executable record = %q; want %q", out.String(), want)
			}
		})
	}
}

func TestOpenCodePartialExtensionReplacementCanRetry(t *testing.T) {
	for _, failure := range []string{"write prefix", "remove one child"} {
		t.Run(failure, func(t *testing.T) {
			home, exe := installFixture(t)
			paths := expectedOpenCodePaths(home, filepath.Join(home, ".config", "opencode"))
			relative := openCodeExtensions()[0]
			target := filepath.Join(paths.Extension.Dir, filepath.FromSlash(relative))
			record := filepath.Join(paths.Extension.Dir, paths.Extension.Record)
			removed, remaining := filepath.Join(target, "removed"), filepath.Join(target, "remaining")
			outside := filepath.Join(paths.Extension.Dir, "operator.ts")
			for _, path := range []string{removed, remaining, outside, record} {
				writeInstallFixture(t, path, "preexisting content")
			}
			injected := errors.New("fixture fault after " + failure)
			write := func(path string, bytes []byte) error {
				if path == target && failure == "write prefix" {
					if err := writeInstallAsset(path, bytes[:4]); err != nil {
						return err
					}
					return injected
				}
				return writeInstallAsset(path, bytes)
			}
			remove := func(path string) error {
				if path == target && failure == "remove one child" {
					if err := os.Remove(removed); err != nil {
						return err
					}
					return injected
				}
				return os.RemoveAll(path)
			}
			var out strings.Builder
			err := installAgentWith("opencode", paths, exe, &out, write, remove)
			assertInstallError(t, err, "failed to install extension into "+target+": "+injected.Error())
			if want := openCodeLines(paths, false); out.String() != want {
				t.Fatalf("output before extension replacement = %q; want %q", out.String(), want)
			}
			assertInstalledSkills(t, paths.SkillsDir)
			assertOpenCodePresets(t, paths)
			assertInstallFile(t, record, "preexisting content")
			if failure == "write prefix" {
				assertInstallFile(t, target, installAsset(t, cafleet.Extensions, "opencode/"+relative)[:4])
			} else {
				assertInstallAbsent(t, removed)
				assertInstallFile(t, remaining, "preexisting content")
			}

			out.Reset()
			if err := Selected(home, exe, []string{"opencode"}, &out); err != nil {
				t.Fatal(err)
			}
			if want := openCodeLines(paths, true); out.String() != want {
				t.Fatalf("retry output = %q; want %q", out.String(), want)
			}
			assertOpenCodeExtension(t, paths, exe)
			assertInstallFile(t, outside, "preexisting content")
		})
	}
}

type failingInstallOutput struct{ err error }

func (f failingInstallOutput) Write([]byte) (int, error) { return 0, f.err }

func installFixture(t *testing.T) (home, executable string) {
	t.Helper()
	for _, key := range []string{"CLAUDE_CONFIG_DIR", "CODEX_HOME", "OPENCODE_CONFIG_DIR", "XDG_CONFIG_HOME"} {
		t.Setenv(key, "")
		if err := os.Unsetenv(key); err != nil {
			t.Fatal(err)
		}
	}
	home = t.TempDir()
	actualHome := t.TempDir()
	t.Setenv("HOME", actualHome)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(actualHome, "xdg"))
	path := filepath.Join(home, "cafleet probe 測試")
	if err := os.WriteFile(path, []byte("fixture executable\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	executable, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		entries, err := os.ReadDir(actualHome)
		if err != nil || len(entries) != 0 {
			t.Errorf("installation used process HOME: entries %v, error %v", entries, err)
		}
	})
	return home, executable
}

func expectedOpenCodePaths(home, base string) Paths {
	return Paths{
		SkillsDir: filepath.Join(home, ".config", "opencode", "skills"),
		Presets: []PresetPath{
			{Source: "opencode/cafleet.md", Target: filepath.Join(base, "agents", "cafleet.md")},
			{Source: "opencode/cafleet-ask.md", Target: filepath.Join(base, "agents", "cafleet-ask.md")},
		},
		Extension: &ExtensionPaths{Prefix: "opencode/", Dir: filepath.Join(base, "plugins"), Record: "cafleet.executable"},
	}
}

func equalInstallPaths(got, want Paths) bool {
	return got.SkillsDir == want.SkillsDir && slices.Equal(got.Presets, want.Presets) && reflect.DeepEqual(got.Extension, want.Extension)
}

func installSkillLine(agent, target string) string {
	var manifests []string
	for key := range cafleet.Skills {
		if strings.Count(key, "/") == 1 && strings.HasSuffix(key, "/SKILL.md") {
			manifests = append(manifests, key)
		}
	}
	slices.Sort(manifests)
	for i, key := range manifests {
		manifests[i] = strings.TrimSuffix(key, "/SKILL.md")
	}
	return fmt.Sprintf("%s: installed %s (v%s) -> %s\n", agent, strings.Join(manifests, ", "), cafleet.Version, target)
}

func installLine(agent, kind, target string) string {
	return fmt.Sprintf("%s: installed %s (v%s) -> %s\n", agent, kind, cafleet.Version, target)
}

func openCodeLines(paths Paths, extension bool) string {
	var out strings.Builder
	out.WriteString(installSkillLine("opencode", paths.SkillsDir))
	for _, preset := range paths.Presets {
		out.WriteString(installLine("opencode", "preset", preset.Target))
	}
	if extension {
		for _, path := range openCodeExtensions() {
			out.WriteString(installLine("opencode", "extension", filepath.Join(paths.Extension.Dir, filepath.FromSlash(path))))
		}
	}
	return out.String()
}

func openCodeExtensions() []string {
	var paths []string
	for key := range cafleet.Extensions {
		if relative, ok := strings.CutPrefix(key, "opencode/"); ok {
			paths = append(paths, relative)
		}
	}
	slices.Sort(paths)
	return paths
}

func assertOpenCodePresets(t *testing.T, paths Paths) {
	t.Helper()
	for _, preset := range paths.Presets {
		assertInstallFile(t, preset.Target, installAsset(t, cafleet.Presets, preset.Source))
	}
}

func assertOpenCodeExtension(t *testing.T, paths Paths, executable string) {
	t.Helper()
	for _, path := range openCodeExtensions() {
		assertInstallFile(t, filepath.Join(paths.Extension.Dir, filepath.FromSlash(path)), installAsset(t, cafleet.Extensions, "opencode/"+path))
	}
	assertInstallFile(t, filepath.Join(paths.Extension.Dir, paths.Extension.Record), executable+"\n")
}

func assertInstalledSkills(t *testing.T, dir string) {
	t.Helper()
	for relative, bytes := range cafleet.Skills {
		assertInstallFile(t, filepath.Join(dir, filepath.FromSlash(relative)), bytes)
	}
}

func assertInstallFile(t *testing.T, path, want string) {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() {
		t.Fatalf("%s is not an installed regular file: %v, %v", path, info, err)
	}
	got, err := os.ReadFile(path)
	if err != nil || string(got) != want {
		t.Fatalf("%s differs from expected bytes (got %d, want %d): %v", path, len(got), len(want), err)
	}
}

func assertInstallAbsent(t *testing.T, path string) {
	t.Helper()
	if info, err := os.Lstat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("unexpected path %s: %v, %v", path, info, err)
	}
}

func assertInstallError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("installation returned %v; want %q", err, want)
	}
}

func installAsset(t *testing.T, tree map[string]string, key string) string {
	t.Helper()
	bytes, ok := tree[key]
	if !ok {
		t.Fatalf("embedded asset missing: %s", key)
	}
	return bytes
}

func mkdirInstall(t *testing.T, path string) {
	t.Helper()
	if err := os.MkdirAll(path, 0o755); err != nil {
		t.Fatal(err)
	}
}

func writeInstallFixture(t *testing.T, path, contents string) {
	t.Helper()
	mkdirInstall(t, filepath.Dir(path))
	if err := writeInstallAsset(path, []byte(contents)); err != nil {
		t.Fatal(err)
	}
}

func writeInstallAsset(path string, bytes []byte) error { return os.WriteFile(path, bytes, 0o666) }
