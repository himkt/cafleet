//go:build darwin || linux

package host

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
)

func TestResolveLaunchExecutableUsesExplicitPathsAndPreservesSymlinkTraversal(t *testing.T) {
	root := t.TempDir()
	cwd := filepath.Join(root, "cwd")
	outside := filepath.Join(root, "elsewhere")
	pathDir := filepath.Join(root, "bin")
	for _, dir := range []string{cwd, filepath.Join(outside, "deep"), pathDir} {
		launchTestMkdir(t, dir)
	}
	launchTestWrite(t, filepath.Join(outside, "native tool"), 0o700)
	launchTestWrite(t, filepath.Join(pathDir, "missing"), 0o700)
	launchTestSymlink(t, filepath.Join(outside, "deep"), filepath.Join(cwd, "link"))
	t.Setenv("PATH", pathDir)

	const relative = "./link/../native tool"
	absolute := cwd + "/" + relative
	for _, command := range []string{relative, absolute} {
		if got, err := ResolveLaunchExecutable(command, cwd); err != nil || got != absolute {
			t.Errorf("resolve explicit command %q = %q, %v; want %q", command, got, err, absolute)
		}
	}
	_, err := ResolveLaunchExecutable("./missing", cwd)
	launchTestError(t, err, fmt.Sprintf(`cannot resolve executable "./missing": No such file or directory (os error %d)`, syscall.ENOENT))
	_, err = ResolveLaunchExecutable("./link", cwd)
	launchTestError(t, err, `cannot resolve executable "./link": expected a regular file`)
}

func TestResolveLaunchExecutableSearchesPATHRelativeToLaunchCwd(t *testing.T) {
	root := t.TempDir()
	cwd := filepath.Join(root, "cwd")
	other := filepath.Join(root, "earlier fallback")
	for _, dir := range []string{filepath.Join(cwd, "tools"), other} {
		launchTestMkdir(t, dir)
	}
	const name = "native"
	launchTestWrite(t, filepath.Join(cwd, name), 0o700)
	launchTestWrite(t, filepath.Join(other, name), 0o700)
	launchTestSymlink(t, filepath.Join(other, name), filepath.Join(cwd, "tools", name))
	for _, tc := range []struct{ name, path, want string }{
		{"relative directory wins", "tools/." + string(os.PathListSeparator) + other, cwd + "/tools/./" + name},
		{"empty entry means cwd", string(os.PathListSeparator) + other, filepath.Join(cwd, name)},
		{"set-but-empty PATH means cwd", "", filepath.Join(cwd, name)},
		{"absolute directory wins before cwd", other + string(os.PathListSeparator), filepath.Join(other, name)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv("PATH", tc.path)
			if got, err := ResolveLaunchExecutable(name, cwd); err != nil || got != tc.want {
				t.Fatalf("PATH lookup = %q, %v; want %q", got, err, tc.want)
			}
		})
	}
	t.Setenv("PATH", "")
	if err := os.Unsetenv("PATH"); err != nil {
		t.Fatal(err)
	}
	_, err := ResolveLaunchExecutable(name, cwd)
	launchTestError(t, err, `executable "native" not found on PATH`)
}

func TestResolveLaunchExecutableSkipsUnusablePATHCandidates(t *testing.T) {
	root := t.TempDir()
	const name = "native"
	launchTestWrite(t, filepath.Join(root, "not-a-directory"), 0o600)
	launchTestMkdir(t, filepath.Join(root, "directory", name))
	for _, dir := range []string{"dangling", "denied", "good"} {
		launchTestMkdir(t, filepath.Join(root, dir))
	}
	launchTestSymlink(t, filepath.Join(root, "missing"), filepath.Join(root, "dangling", name))
	launchTestWrite(t, filepath.Join(root, "denied", name), 0o600)
	good := filepath.Join(root, "good", name)
	launchTestWrite(t, good, 0o700)
	entries := []string{"not-a-directory", "directory", "dangling", "denied", "good"}
	t.Setenv("PATH", strings.Join(entries, string(os.PathListSeparator)))
	if got, err := ResolveLaunchExecutable(name, root); err != nil || got != good {
		t.Fatalf("lookup past unusable candidates = %q, %v; want %q", got, err, good)
	}
	t.Setenv("PATH", strings.Join(entries[:4], string(os.PathListSeparator)))
	_, err := ResolveLaunchExecutable(name, root)
	launchTestError(t, err, fmt.Sprintf(`cannot execute "native" from PATH: Permission denied (os error %d)`, syscall.EACCES))
	t.Setenv("PATH", strings.Join(entries[:3], string(os.PathListSeparator)))
	_, err = ResolveLaunchExecutable(name, root)
	launchTestError(t, err, `executable "native" not found on PATH`)
}

func TestResolveLaunchExecutableStopsOnHardPATHError(t *testing.T) {
	root := t.TempDir()
	for _, dir := range []string{"denied", "loop", "good"} {
		launchTestMkdir(t, filepath.Join(root, dir))
	}
	launchTestWrite(t, filepath.Join(root, "denied", "native"), 0o600)
	launchTestWrite(t, filepath.Join(root, "good", "native"), 0o700)
	loop := filepath.Join(root, "loop", "native")
	launchTestSymlink(t, "native", loop)
	t.Setenv("PATH", strings.Join([]string{"denied", "loop", "good"}, string(os.PathListSeparator)))
	_, err := ResolveLaunchExecutable("native", root)
	launchTestError(t, err, fmt.Sprintf("cannot access executable %q: Too many levels of symbolic links (os error %d)", loop, syscall.ELOOP))
}

func TestResolveLaunchExecutableChecksAccessAsOwner(t *testing.T) {
	if os.Getuid() == 0 {
		t.Skip("root may execute a regular file with any execute bit")
	}
	cwd := t.TempDir()
	launchTestWrite(t, filepath.Join(cwd, "group-only"), 0o010)
	_, err := ResolveLaunchExecutable("./group-only", cwd)
	launchTestError(t, err, fmt.Sprintf(`cannot resolve executable "./group-only": Permission denied (os error %d)`, syscall.EACCES))
}

func launchTestMkdir(t *testing.T, dir string) {
	t.Helper()
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
}

func launchTestWrite(t *testing.T, path string, mode os.FileMode) {
	t.Helper()
	if err := os.WriteFile(path, []byte("private launch fixture\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatal(err)
	}
}

func launchTestSymlink(t *testing.T, target, path string) {
	t.Helper()
	if err := os.Symlink(target, path); err != nil {
		t.Fatal(err)
	}
}

func launchTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
