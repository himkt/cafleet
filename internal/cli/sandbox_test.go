package cli

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"syscall"
	"testing"
	"time"
)

const cliTestExecutable = "cafleet"
const cliDatabaseDirectory = "home/.local/share/cafleet"

type cliSandbox struct {
	root string
}

func (s cliSandbox) coverageDirectory() string {
	// Both directories share the private test parent. Effect checks snapshot the CLI directory.
	return s.root + "-coverage"
}

func (s cliSandbox) environment() []string {
	return []string{
		"HOME=" + filepath.Join(s.root, "home"),
		"XDG_CONFIG_HOME=" + filepath.Join(s.root, "config"),
		"XDG_DATA_HOME=" + filepath.Join(s.root, "data"),
		"XDG_RUNTIME_DIR=" + filepath.Join(s.root, "runtime"),
		"CLAUDE_CONFIG_DIR=" + filepath.Join(s.root, "claude"),
		"CODEX_HOME=" + filepath.Join(s.root, "codex"),
		"OPENCODE_CONFIG_DIR=" + filepath.Join(s.root, "opencode"),
		"TMPDIR=" + filepath.Join(s.root, "tmp"),
		"GOCOVERDIR=" + s.coverageDirectory(),
		"LC_ALL=C",
	}
}

var cliDirectories = []string{
	"home", "home/.local", "home/.local/share", cliDatabaseDirectory,
	"config", "data", "runtime", "claude", "codex", "opencode", "tmp", "databases",
}

func newCLISandbox(t *testing.T) cliSandbox {
	t.Helper()
	scratch, err := os.MkdirTemp(t.TempDir(), "operator's ")
	if err != nil {
		t.Fatal(err)
	}
	root, err := filepath.EvalSymlinks(scratch)
	if err != nil {
		t.Fatal(err)
	}
	for _, dir := range cliDirectories {
		if err := os.Mkdir(filepath.Join(root, dir), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	sandbox := cliSandbox{root: root}
	if err := os.Mkdir(sandbox.coverageDirectory(), 0o700); err != nil {
		t.Fatal(err)
	}
	return sandbox
}

func (s cliSandbox) validate(cwd string, env, args []string) error {
	canonical, err := filepath.EvalSymlinks(s.root)
	if err != nil {
		return err
	}
	if !filepath.IsAbs(s.root) || canonical != s.root || cwd != s.root {
		return fmt.Errorf("working directory must be the canonical CLI scratch directory: %q", s.root)
	}
	versionOnly := slices.Equal(args, []string{"--version"})
	doctor := allowedDoctorArgs(s, args)
	if !versionOnly && !doctor && !allowedSetupArgs(s, args) {
		return errors.New("arguments must match a confined CLI scenario")
	}
	if !slices.Equal(slices.Sorted(slices.Values(env)), slices.Sorted(slices.Values(s.commandEnvironment(args)))) {
		return errors.New("environment must select the private CLI home, configuration, and runtime")
	}
	dirs := append([]string{"."}, cliDirectories...)
	if doctor {
		dirs = append(dirs, doctorStubDirectory)
	}
	paths := []string{s.coverageDirectory()}
	for _, dir := range dirs {
		paths = append(paths, filepath.Join(s.root, dir))
	}
	for _, path := range paths {
		info, err := os.Lstat(path)
		if err != nil {
			return err
		}
		if !info.IsDir() || info.Mode().Perm() != 0o700 {
			return fmt.Errorf("CLI directory must have mode 0700: %q", path)
		}
	}
	if !versionOnly {
		return filepath.WalkDir(s.root, func(path string, entry fs.DirEntry, err error) error {
			if err != nil {
				return err
			}
			info, err := entry.Info()
			if err != nil {
				return err
			}
			if info.IsDir() {
				return nil
			}
			stat, ok := info.Sys().(*syscall.Stat_t)
			if !info.Mode().IsRegular() || !ok || stat.Nlink != 1 {
				return fmt.Errorf("CLI scratch requires regular files without links: %q", path)
			}
			return nil
		})
	}
	databases, err := os.ReadDir(filepath.Join(s.root, cliDatabaseDirectory))
	if err != nil {
		return err
	}
	if len(databases) != 0 {
		return errors.New("CLI default database directory must be empty")
	}
	return nil
}

func (s cliSandbox) commandEnvironment(args []string) []string {
	env := s.environment()
	if allowedDoctorArgs(s, args) {
		env = append(env, "PATH="+filepath.Join(s.root, doctorStubDirectory))
	}
	return env
}

func TestMain(m *testing.M) {
	if filepath.Base(os.Args[0]) != cliTestExecutable {
		os.Exit(m.Run())
	}
	status, err := runCLIChild()
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(125)
	}
	os.Exit(status)
}

func runCLIChild() (int, error) {
	executable, err := os.Executable()
	if err != nil {
		return 0, err
	}
	if filepath.Base(executable) != cliTestExecutable {
		return 0, errors.New("CLI child must run from its scratch executable")
	}
	info, err := os.Lstat(executable)
	if err != nil {
		return 0, err
	}
	if !info.Mode().IsRegular() || info.Mode().Perm() != 0o700 {
		return 0, errors.New("CLI executable must be a regular file with mode 0700")
	}
	cwd, err := os.Getwd()
	if err != nil {
		return 0, err
	}
	sandbox := cliSandbox{root: filepath.Dir(executable)}
	if err := sandbox.validate(cwd, os.Environ(), os.Args[1:]); err != nil {
		return 0, err
	}
	return Run(os.Args[1:], os.Stdout, os.Stderr), nil
}

func TestCLIConfinement(t *testing.T) {
	for _, name := range []string{"outside cwd", "inherited home", "missing runtime", "symlinked config", "symlinked coverage", "database override", "existing database sidecar", "setup database override", "linked setup database", "linked setup sidecar", "linked installed asset"} {
		t.Run(name, func(t *testing.T) {
			sandbox := newCLISandbox(t)
			cwd, env, args := sandbox.root, sandbox.environment(), []string{"--version"}
			if err := sandbox.validate(cwd, env, args); err != nil {
				t.Fatalf("valid sandbox: %v", err)
			}
			switch name {
			case "outside cwd":
				cwd = t.TempDir()
			case "inherited home":
				env[0] = "HOME=" + t.TempDir()
			case "missing runtime":
				env = slices.Delete(env, 3, 4)
			case "symlinked config", "symlinked coverage":
				path := filepath.Join(sandbox.root, "config")
				if name == "symlinked coverage" {
					path = sandbox.coverageDirectory()
				}
				if err := os.Remove(path); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(t.TempDir(), path); err != nil {
					t.Fatal(err)
				}
			case "database override":
				args = append(args, "--database-url=sqlite:////outside.db")
			case "existing database sidecar":
				sidecar := filepath.Join(sandbox.root, cliDatabaseDirectory, "cafleet.db-wal")
				if err := os.Symlink(filepath.Join(t.TempDir(), "outside"), sidecar); err != nil {
					t.Fatal(err)
				}
			case "setup database override":
				args = []string{"setup", "--database-url", "sqlite:////outside.db"}
			case "linked setup database", "linked setup sidecar", "linked installed asset":
				args = []string{"setup"}
				target := sandbox.defaultSetupDatabase()
				switch name {
				case "linked setup sidecar":
					target += "-wal"
				case "linked installed asset":
					target = filepath.Join(sandbox.root, "codex", "hooks.json")
				}
				outside := filepath.Join(t.TempDir(), "outside")
				if err := os.WriteFile(outside, []byte("outside"), 0o600); err != nil {
					t.Fatal(err)
				}
				var err error
				if name == "linked setup database" {
					err = os.Symlink(outside, target)
				} else {
					err = os.Link(outside, target)
				}
				if err != nil {
					t.Fatal(err)
				}
			}
			if err := sandbox.validate(cwd, env, args); err == nil {
				t.Fatal("accepted an unconfined CLI launch")
			}
		})
	}
}

type processObservation struct {
	Stdout string
	Stderr string
	Status int
}

func (o processObservation) String() string {
	return fmt.Sprintf("status %d, stdout %q, stderr %q", o.Status, o.Stdout, o.Stderr)
}

func observeCLI(t *testing.T, sandbox cliSandbox, executable string, args ...string) processObservation {
	t.Helper()
	if !filepath.IsAbs(executable) {
		t.Fatalf("expected an absolute CLI executable path: %q", executable)
	}
	env := sandbox.commandEnvironment(args)
	if err := sandbox.validate(sandbox.root, env, args); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, executable, args...)
	cmd.Dir = sandbox.root
	cmd.Env = env
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		var exit *exec.ExitError
		if !errors.As(err, &exit) || ctx.Err() != nil {
			t.Fatalf("run %q: %v (context: %v)", executable, err, ctx.Err())
		}
	}
	if err := sandbox.validate(sandbox.root, env, args); err != nil {
		t.Fatalf("after running %q: %v", executable, err)
	}
	return processObservation{Stdout: stdout.String(), Stderr: stderr.String(), Status: cmd.ProcessState.ExitCode()}
}

func copyCLIExecutable(t *testing.T, sandbox cliSandbox) string {
	t.Helper()
	source, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	target := filepath.Join(sandbox.root, cliTestExecutable)
	binary, err := os.ReadFile(source)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(target, binary, 0o700); err != nil {
		t.Fatal(err)
	}
	return target
}

func TestCLIVersion(t *testing.T) {
	sandbox := newCLISandbox(t)
	executable := copyCLIExecutable(t, sandbox)

	version, err := os.ReadFile(filepath.Join("..", "..", "VERSION"))
	if err != nil {
		t.Fatal(err)
	}
	if !regexp.MustCompile(`\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\n\z`).Match(version) {
		t.Fatalf("invalid canonical VERSION: %q", version)
	}
	want := processObservation{Stdout: "cafleet " + string(version)}
	got := observeCLI(t, sandbox, executable, "--version")
	if got != want {
		t.Errorf("--version: %v; want %v", got, want)
	}
}
