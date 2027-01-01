package main

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"testing"
	"time"
)

const pipeTestExecutable = "cafleet-closed-pipe"

func pipeTestEnv(root string) []string {
	return []string{
		"HOME=" + filepath.Join(root, "home"),
		"XDG_CONFIG_HOME=" + filepath.Join(root, "config"),
		"XDG_RUNTIME_DIR=" + filepath.Join(root, "runtime"),
		"TMPDIR=" + filepath.Join(root, "tmp"),
		"GOCOVERDIR=" + filepath.Join(root, "coverage"),
		"LC_ALL=C",
	}
}

func TestMain(m *testing.M) {
	if filepath.Base(os.Args[0]) != pipeTestExecutable {
		os.Exit(m.Run())
	}
	executable, err := os.Executable()
	cwd, cwdErr := os.Getwd()
	root := filepath.Dir(executable)
	if err != nil || cwdErr != nil || filepath.Base(executable) != pipeTestExecutable ||
		!filepath.IsAbs(root) || cwd != root || !slices.Equal(os.Args[1:], []string{"--version"}) ||
		!slices.Equal(slices.Sorted(slices.Values(os.Environ())), slices.Sorted(slices.Values(pipeTestEnv(root)))) {
		os.Stderr.WriteString("invalid closed-pipe test invocation\n")
		os.Exit(125)
	}
	main()
	os.Exit(125)
}

func TestVersionWithClosedStdoutPipe(t *testing.T) {
	scratch, err := os.MkdirTemp(t.TempDir(), "closed-pipe-")
	if err != nil {
		t.Fatal(err)
	}
	root, err := filepath.EvalSymlinks(scratch)
	if err != nil {
		t.Fatal(err)
	}
	for _, dir := range []string{"home", "config", "runtime", "tmp", "coverage"} {
		if err := os.Mkdir(filepath.Join(root, dir), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	source, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	binary, err := os.ReadFile(source)
	if err != nil {
		t.Fatal(err)
	}
	candidate := filepath.Join(root, pipeTestExecutable)
	if err := os.WriteFile(candidate, binary, 0o700); err != nil {
		t.Fatal(err)
	}
	if reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE"); ok {
		t.Run("Rust", func(t *testing.T) {
			assertClosedPipeExit(t, root, reference)
		})
	}
	t.Run("Go", func(t *testing.T) {
		assertClosedPipeExit(t, root, candidate)
	})
}

func assertClosedPipeExit(t *testing.T, root, executable string) {
	t.Helper()
	if !filepath.IsAbs(executable) {
		t.Fatalf("expected absolute executable path, got %q", executable)
	}
	reader, writer, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer writer.Close()
	if err := reader.Close(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, executable, "--version")
	cmd.Dir, cmd.Env = root, pipeTestEnv(root)
	cmd.Stdout = writer
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil || stderr.Len() != 0 {
		t.Fatalf("--version with a closed stdout reader: %v, stderr %q", err, stderr.String())
	}
}
