package install

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"syscall"
	"testing"
)

func TestInstallPromptHookWritesExactBytesAndPreservesExistingConfig(t *testing.T) {
	for _, backend := range []struct{ agent, config string }{
		{"claude", "settings.json"},
		{"codex", "hooks.json"},
	} {
		t.Run(backend.agent, func(t *testing.T) {
			skills := newHookTestSkills(t)
			base := filepath.Dir(skills)
			fragment := hookTestFragment(skills)
			config := filepath.Join(base, backend.config)
			bin := hookTestCanonicalDir(t)
			executable := writeHookTestExecutable(t, bin, `cafleet ' " \ $; &<> 雪`)
			alias := filepath.Join(bin, "alias")
			if err := os.Symlink(executable, alias); err != nil {
				t.Fatal(err)
			}
			quoted := "'" + bin + `/cafleet '\'' " \ $; &<> 雪'`
			want := hookTestJSON(quoted, backend.agent)
			if err := installPromptHook(backend.agent, skills, alias); err != nil {
				t.Fatal(err)
			}
			assertHookTestFile(t, fragment, want)
			assertHookTestFile(t, config, want)
			assertHookTestMode(t, config, 0o600)
			ordinaryFile := filepath.Join(bin, "ordinary file")
			if err := os.WriteFile(ordinaryFile, nil, 0o666); err != nil {
				t.Fatal(err)
			}
			info, err := os.Stat(ordinaryFile)
			if err != nil {
				t.Fatal(err)
			}
			assertHookTestMode(t, fragment, info.Mode())

			const original = " { \"operator\": true }\n"
			if err := os.WriteFile(config, []byte(original), 0o600); err != nil {
				t.Fatal(err)
			}
			if err := os.Chmod(config, 0o640); err != nil {
				t.Fatal(err)
			}
			updated := writeHookTestExecutable(t, bin, "new cafleet")
			if err := installPromptHook(backend.agent, skills, updated); err != nil {
				t.Fatal(err)
			}
			assertHookTestFile(t, fragment, hookTestJSON("'"+updated+"'", backend.agent))
			assertHookTestFile(t, config, original)
			assertHookTestMode(t, config, 0o640)
			assertHookTestEntries(t, base, backend.config, "skills")
		})
	}
}

func TestInstallPromptHookValidatesCanonicalExecutableBeforeWriting(t *testing.T) {
	for _, name := range []string{"carriage\rreturn", "line\nfeed", "invalid-\xff", "missing"} {
		t.Run(strconv.QuoteToASCII(name), func(t *testing.T) {
			skills := newHookTestSkills(t)
			base := filepath.Dir(skills)
			executable := filepath.Join(hookTestCanonicalDir(t), name)
			if name != "missing" {
				if err := os.WriteFile(executable, nil, 0o700); err != nil {
					if name == "invalid-\xff" && (errors.Is(err, syscall.EINVAL) || errors.Is(err, syscall.EILSEQ)) {
						t.Skipf("filesystem rejects invalid UTF-8 filenames: %v", err)
					}
					t.Fatal(err)
				}
			}
			alias := filepath.Join(base, "alias")
			if err := os.Symlink(executable, alias); err != nil {
				t.Fatal(err)
			}
			err := installPromptHook("codex", skills, alias)
			if name == "missing" {
				if !errors.Is(err, fs.ErrNotExist) {
					t.Fatalf("missing executable: got %v, want not-exist error", err)
				}
			} else if err == nil || err.Error() != "hook executable requires a single-line UTF-8 path" {
				t.Fatalf("invalid executable path: got %v, want single-line UTF-8 error", err)
			}
			assertHookTestEntries(t, base, "alias", "skills")
			assertHookTestEntries(t, filepath.Dir(hookTestFragment(skills)))
		})
	}
}

func TestInstallPromptHookLeavesOpenCodeToExtensionInstall(t *testing.T) {
	base := hookTestCanonicalDir(t)
	if err := installPromptHook("opencode", filepath.Join(base, "skills"), filepath.Join(base, "absent")); err != nil {
		t.Fatal(err)
	}
	assertHookTestEntries(t, base)
}

func TestInstallPromptHookStopsAfterFragmentWriteFailure(t *testing.T) {
	skills := newHookTestSkills(t)
	fragment := hookTestFragment(skills)
	if err := os.Mkdir(fragment, 0o700); err != nil {
		t.Fatal(err)
	}
	executable := writeHookTestExecutable(t, hookTestCanonicalDir(t), "test executable")
	err := installPromptHookWith("codex", skills, executable, func(string, string) (*os.File, error) {
		t.Fatal("temporary config creation after fragment write failure")
		return nil, nil
	}, os.Link)
	if !errors.Is(err, syscall.EISDIR) {
		t.Fatalf("fragment write: got %v, want is-a-directory error", err)
	}
	assertHookTestEntries(t, filepath.Dir(skills), "skills")
	assertHookTestEntries(t, fragment)
}

func TestInstallPromptHookRetainsFragmentAndCleansUpFailedPublication(t *testing.T) {
	forced := errors.New("forced hook configuration failure")
	for _, phase := range []string{"create", "write", "publish"} {
		t.Run(phase, func(t *testing.T) {
			skills := newHookTestSkills(t)
			base := filepath.Dir(skills)
			executable := writeHookTestExecutable(t, hookTestCanonicalDir(t), "test executable")
			want := hookTestJSON("'"+executable+"'", "codex")
			createTemp := func(dir, pattern string) (*os.File, error) {
				assertHookTestFile(t, hookTestFragment(skills), want)
				if dir != base {
					t.Fatalf("temporary config directory = %q, want %q", dir, base)
				}
				if phase == "create" {
					return nil, forced
				}
				file, err := os.CreateTemp(dir, pattern)
				if err != nil || phase != "write" {
					return file, err
				}
				if err := file.Close(); err != nil {
					t.Fatal(err)
				}
				return os.Open(file.Name())
			}
			publish := func(temp, target string) error {
				if phase != "publish" || target != filepath.Join(base, "hooks.json") {
					t.Fatalf("unexpected publish in %s phase to %s", phase, target)
				}
				assertHookTestFile(t, temp, want)
				return forced
			}
			err := installPromptHookWith("codex", skills, executable, createTemp, publish)
			wantErr := forced
			if phase == "write" {
				wantErr = syscall.EBADF
			}
			if !errors.Is(err, wantErr) {
				t.Fatalf("%s error = %v, want %v", phase, err, wantErr)
			}
			assertHookTestFile(t, hookTestFragment(skills), want)
			assertHookTestEntries(t, base, "skills")
		})
	}
}

func TestInstallPromptHookPreservesConfigCreatedBeforePublication(t *testing.T) {
	skills := newHookTestSkills(t)
	base := filepath.Dir(skills)
	executable := writeHookTestExecutable(t, hookTestCanonicalDir(t), "test executable")
	const original = "{\"operator\":true}\n"
	config := filepath.Join(base, "settings.json")
	want := hookTestJSON("'"+executable+"'", "claude")
	err := installPromptHookWith("claude", skills, executable, os.CreateTemp, func(temp, target string) error {
		if target != config {
			t.Fatalf("publish target = %q, want %q", target, config)
		}
		assertHookTestFile(t, temp, want)
		if err := os.WriteFile(target, []byte(original), 0o600); err != nil {
			t.Fatal(err)
		}
		return os.Link(temp, target)
	})
	if err != nil {
		t.Fatal(err)
	}
	assertHookTestFile(t, config, original)
	assertHookTestFile(t, hookTestFragment(skills), want)
	assertHookTestEntries(t, base, "settings.json", "skills")
}

func hookTestCanonicalDir(t *testing.T) string {
	t.Helper()
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	return dir
}

func newHookTestSkills(t *testing.T) string {
	t.Helper()
	skills := filepath.Join(hookTestCanonicalDir(t), "skills")
	if err := os.MkdirAll(filepath.Dir(hookTestFragment(skills)), 0o700); err != nil {
		t.Fatal(err)
	}
	return skills
}

func hookTestFragment(skills string) string {
	return filepath.Join(skills, "cafleet", "lookup-hook.json")
}

func writeHookTestExecutable(t *testing.T, dir, name string) string {
	t.Helper()
	path := filepath.Join(dir, name)
	if err := os.WriteFile(path, nil, 0o700); err != nil {
		t.Fatal(err)
	}
	return path
}

func hookTestJSON(quoted, agent string) string {
	command := `[ "$CAFLEET_LOOKUP_EXE" = ` + quoted + ` ] || exit 0; exec ` + quoted + ` internal-lookup ` + agent
	return `{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":` + strconv.Quote(command) + `,"timeout":2}]}]}}` + "\n"
}

func assertHookTestFile(t *testing.T, path, want string) {
	t.Helper()
	contents, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(contents) != want {
		t.Fatalf("%s bytes = %q, want %q", path, contents, want)
	}
}

func assertHookTestMode(t *testing.T, path string, want fs.FileMode) {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode() != want {
		t.Fatalf("%s mode = %v, want %v", path, info.Mode(), want)
	}
}

func assertHookTestEntries(t *testing.T, path string, want ...string) {
	t.Helper()
	entries, err := os.ReadDir(path)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, entry := range entries {
		names = append(names, entry.Name())
	}
	if !slices.Equal(names, want) {
		t.Fatalf("%s entries = %q, want %q", path, names, want)
	}
}
