package cli

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet"
)

const parityExecutable = "cafleet-parity"
const parityDatabaseDirectory = "home/.local/share/cafleet"

type paritySandbox struct {
	root string
}

func (s paritySandbox) coverageDirectory() string {
	// Both directories share the private test parent. Effect checks snapshot the CLI directory.
	return s.root + "-coverage"
}

func (s paritySandbox) environment() []string {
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

var parityDirectories = []string{
	"home", "home/.local", "home/.local/share", parityDatabaseDirectory,
	"config", "data", "runtime", "claude", "codex", "opencode", "tmp", "databases",
}

func newParitySandbox(t *testing.T) paritySandbox {
	t.Helper()
	scratch, err := os.MkdirTemp(t.TempDir(), "parity's ")
	if err != nil {
		t.Fatal(err)
	}
	root, err := filepath.EvalSymlinks(scratch)
	if err != nil {
		t.Fatal(err)
	}
	for _, dir := range parityDirectories {
		if err := os.Mkdir(filepath.Join(root, dir), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	sandbox := paritySandbox{root: root}
	if err := os.Mkdir(sandbox.coverageDirectory(), 0o700); err != nil {
		t.Fatal(err)
	}
	return sandbox
}

func (s paritySandbox) validate(cwd string, env, args []string) error {
	canonical, err := filepath.EvalSymlinks(s.root)
	if err != nil {
		return err
	}
	if !filepath.IsAbs(s.root) || canonical != s.root || cwd != s.root {
		return fmt.Errorf("working directory must be the canonical parity scratch directory: %q", s.root)
	}
	versionOnly := slices.Equal(args, []string{"--version"})
	doctor := allowedParityDoctor(s, args)
	if !versionOnly && !doctor && !allowedParitySetup(s, args) {
		return errors.New("arguments must match a confined parity scenario")
	}
	if !slices.Equal(slices.Sorted(slices.Values(env)), slices.Sorted(slices.Values(s.parityEnvironment(args)))) {
		return errors.New("environment must select the private parity home, configuration, and runtime")
	}
	dirs := append([]string{"."}, parityDirectories...)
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
			return fmt.Errorf("parity directory must have mode 0700: %q", path)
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
				return fmt.Errorf("parity scratch requires regular files without links: %q", path)
			}
			return nil
		})
	}
	databases, err := os.ReadDir(filepath.Join(s.root, parityDatabaseDirectory))
	if err != nil {
		return err
	}
	if len(databases) != 0 {
		return errors.New("parity default database directory must be empty")
	}
	return nil
}

func (s paritySandbox) parityEnvironment(args []string) []string {
	env := s.environment()
	if allowedParityDoctor(s, args) {
		env = append(env, "PATH="+filepath.Join(s.root, doctorStubDirectory))
	}
	return env
}

func TestMain(m *testing.M) {
	if filepath.Base(os.Args[0]) != parityExecutable {
		os.Exit(m.Run())
	}
	status, err := runParityChild()
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(125)
	}
	os.Exit(status)
}

func runParityChild() (int, error) {
	executable, err := os.Executable()
	if err != nil {
		return 0, err
	}
	if filepath.Base(executable) != parityExecutable {
		return 0, errors.New("parity child must run from its scratch executable")
	}
	info, err := os.Lstat(executable)
	if err != nil {
		return 0, err
	}
	if !info.Mode().IsRegular() || info.Mode().Perm() != 0o700 {
		return 0, errors.New("parity executable must be a regular file with mode 0700")
	}
	cwd, err := os.Getwd()
	if err != nil {
		return 0, err
	}
	sandbox := paritySandbox{root: filepath.Dir(executable)}
	if err := sandbox.validate(cwd, os.Environ(), os.Args[1:]); err != nil {
		return 0, err
	}
	return Run(os.Args[1:], os.Stdout, os.Stderr), nil
}

func TestParityConfinement(t *testing.T) {
	for _, name := range []string{"outside cwd", "inherited home", "missing runtime", "symlinked config", "symlinked coverage", "database override", "existing database sidecar", "setup database override", "linked setup database", "linked setup sidecar", "linked installed asset"} {
		t.Run(name, func(t *testing.T) {
			sandbox := newParitySandbox(t)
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
				sidecar := filepath.Join(sandbox.root, parityDatabaseDirectory, "cafleet.db-wal")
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
				t.Fatal("accepted an unconfined parity launch")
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

func observeParity(t *testing.T, sandbox paritySandbox, executable string, args ...string) processObservation {
	t.Helper()
	if !filepath.IsAbs(executable) {
		t.Fatalf("expected an absolute parity executable path: %q", executable)
	}
	env := sandbox.parityEnvironment(args)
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

func copyParityExecutable(t *testing.T, source, target string) string {
	t.Helper()
	if !filepath.IsAbs(source) {
		t.Fatalf("expected an absolute parity executable path: %q", source)
	}
	binary, err := os.ReadFile(source)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(target, binary, 0o700); err != nil {
		t.Fatal(err)
	}
	return target
}

func goParityExecutable(t *testing.T, sandbox paritySandbox) string {
	t.Helper()
	source, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	return copyParityExecutable(t, source, filepath.Join(sandbox.root, parityExecutable))
}

func TestParityVersion(t *testing.T) {
	sandbox := newParitySandbox(t)
	goExecutable := goParityExecutable(t, sandbox)

	version, err := os.ReadFile(filepath.Join("..", "..", "VERSION"))
	if err != nil {
		t.Fatal(err)
	}
	if !regexp.MustCompile(`\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\n\z`).Match(version) {
		t.Fatalf("invalid canonical VERSION: %q", version)
	}
	want := processObservation{Stdout: "cafleet " + string(version)}
	goVersion := observeParity(t, sandbox, goExecutable, "--version")
	if goVersion != want {
		t.Errorf("Go --version: %v; want %v", goVersion, want)
	}
	if reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE"); ok {
		rustVersion := observeParity(t, newParitySandbox(t), reference, "--version")
		if rustVersion != want {
			t.Errorf("Rust --version: %v; want %v", rustVersion, want)
		}
		if goVersion != rustVersion {
			t.Errorf("--version differs: Go (%v), Rust (%v)", goVersion, rustVersion)
		}
	}
}

type assetObservation struct {
	Version    string
	SchemaSQL  string
	Skills     map[string]string
	Presets    map[string]string
	Extensions map[string]string
}

func TestParityAssets(t *testing.T) {
	path, hasObservation := os.LookupEnv("CAFLEET_RUST_OBSERVATION")
	_, hasReference := os.LookupEnv("CAFLEET_RUST_REFERENCE")
	if !hasObservation && !hasReference {
		t.Skip("Rust parity inputs are supplied by mise //:go-parity")
	}
	if !hasObservation || !hasReference || !filepath.IsAbs(path) {
		t.Fatal("parity requires CAFLEET_RUST_REFERENCE and an absolute CAFLEET_RUST_OBSERVATION")
	}
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	if !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 {
		t.Fatalf("Rust observation must be a private regular file: %q", path)
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(data, &fields); err != nil {
		t.Fatalf("decode Rust observation: %v", err)
	}
	required := []string{"Version", "SchemaSQL", "Skills", "Presets", "Extensions"}
	if len(fields) != len(required) {
		t.Fatalf("Rust observation must contain exactly %v", required)
	}
	for _, field := range required {
		if value, ok := fields[field]; !ok || string(value) == "null" {
			t.Fatalf("Rust observation requires field %q", field)
		}
	}
	var rust assetObservation
	if err := json.Unmarshal(data, &rust); err != nil {
		t.Fatalf("decode Rust observation fields: %v", err)
	}
	goAssets := assetObservation{
		Version: cafleet.Version, SchemaSQL: cafleet.SchemaSQL, Skills: cafleet.Skills,
		Presets: cafleet.Presets, Extensions: cafleet.Extensions,
	}
	if goAssets.Version != rust.Version {
		t.Errorf("embedded version differs: Go %q, Rust %q", goAssets.Version, rust.Version)
	}
	if goAssets.SchemaSQL != rust.SchemaSQL {
		t.Errorf("embedded schema differs: Go %d bytes, Rust %d bytes", len(goAssets.SchemaSQL), len(rust.SchemaSQL))
	}
	for _, group := range []struct {
		name     string
		goAssets map[string]string
		rust     map[string]string
	}{
		{"Skills", goAssets.Skills, rust.Skills},
		{"Presets", goAssets.Presets, rust.Presets},
		{"Extensions", goAssets.Extensions, rust.Extensions},
	} {
		if maps.Equal(group.goAssets, group.rust) {
			continue
		}
		for _, key := range slices.Sorted(maps.Keys(group.goAssets)) {
			if value, ok := group.rust[key]; !ok || value != group.goAssets[key] {
				t.Errorf("%s asset %q is absent or differs in Rust", group.name, key)
			}
		}
		for _, key := range slices.Sorted(maps.Keys(group.rust)) {
			if _, ok := group.goAssets[key]; !ok {
				t.Errorf("%s asset %q is absent in Go", group.name, key)
			}
		}
	}
}
