//go:build darwin || linux

package artifact

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"

	"github.com/himkt/cafleet/internal/storage"
)

const pathsTestInstance = "0123456789abcdef0123456789abcdef"

func TestRuntimePathsMatchCanonicalNames(t *testing.T) {
	for _, tc := range []struct {
		device uint64
		name   string
	}{
		{12, "ve3ca5c3r5cemo7wrsz62mow3s"},
		{13, "ob2pvmhabkyw3pxv4wea6gwur2"},
	} {
		identity := pathsTestDecode(t, fmt.Sprintf(`{"inode":18446744073709551615,"instance_id":%q,"device":%d,"canonical_path":"/tmp/雪<&>/registry.db"}`, pathsTestInstance, tc.device))
		dir := filepath.Join("/tmp/雪<&>", ".cafleet-runs", tc.name)
		manifest := filepath.Join(dir, "identity.json")
		namespace, err := ForDatabase(identity)
		if err != nil || namespace.NamespaceDir != dir || namespace.NamespaceManifest != manifest {
			t.Fatalf("device %d namespace = %+v, %v; want %s and %s", tc.device, namespace, err, dir, manifest)
		}
		paths, err := ForRun(identity, 42)
		run := filepath.Join(dir, "42")
		if err != nil || paths.NamespaceDir != dir || paths.NamespaceManifest != manifest || paths.RunDir != run ||
			paths.Descriptor != filepath.Join(run, "launch.json") || paths.ControlSocket != filepath.Join(run, "control.sock") || paths.OwnerLock != filepath.Join(run, "owner.lock") {
			t.Fatalf("device %d yielded unexpected run paths: %+v, %v", tc.device, paths, err)
		}
	}
}

func TestRuntimePathsRejectInvalidInputs(t *testing.T) {
	identity, _ := pathsTestIdentity(t, "/tmp/registry.db")
	for _, id := range []int64{0, -1} {
		_, err := ForRun(identity, id)
		pathsTestError(t, err, "runtime run ID must be positive")
	}
	_, err := ForDatabase(storage.Identity{})
	if err == nil {
		t.Fatal("zero storage identity did not fail")
	}
	root, _ := pathsTestIdentity(t, "/")
	_, err = ForDatabase(root)
	pathsTestError(t, err, "database parent required")
}

func TestRuntimeSocketPathLimitAppliesToCompleteByteLength(t *testing.T) {
	root, err := os.MkdirTemp("/tmp", "cafleet-paths-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(root); err != nil {
			t.Error(err)
		}
	})
	canonicalRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	limit := 107
	if runtime.GOOS == "darwin" {
		limit = 103
	}
	const runID = 123
	suffix := filepath.Join(".cafleet-runs", strings.Repeat("x", 26), "123", "control.sock")
	padding := limit - len(filepath.Join(canonicalRoot, "é", suffix))
	for _, over := range []int{0, 1} {
		parent := filepath.Join(canonicalRoot, strings.Repeat("x", padding+over)+"é")
		pathsTestMkdir(t, parent)
		identity, _ := pathsTestIdentity(t, filepath.Join(parent, "db"))
		paths, err := ForRun(identity, runID)
		if over == 0 {
			if err != nil || len(paths.ControlSocket) != limit {
				t.Fatalf("exact socket limit = %q, %v; want %d bytes", paths.ControlSocket, err, limit)
			}
		} else {
			pathsTestError(t, err, "complete runtime socket path exceeds platform limit")
		}
		if entries, err := os.ReadDir(parent); err != nil || len(entries) != 0 {
			t.Fatalf("ForRun changed database parent: %v, %v", entries, err)
		}
	}
}

func TestNamespaceInitializePublishesPrivateManifestOnce(t *testing.T) {
	namespace, identity, expected := pathsTestNamespace(t)
	if err := namespace.Validate(identity); err == nil {
		t.Fatal("an uninitialized namespace passed validation")
	}
	if _, err := os.Lstat(filepath.Dir(namespace.NamespaceDir)); !os.IsNotExist(err) {
		t.Fatalf("construction or validation created the namespace root: %v", err)
	}

	const publishers = 12
	var wg sync.WaitGroup
	start := make(chan struct{})
	results := make(chan error, publishers)
	for range publishers {
		wg.Go(func() {
			<-start
			results <- namespace.Initialize(identity)
		})
	}
	close(start)
	wg.Wait()
	close(results)
	for err := range results {
		if err != nil {
			t.Errorf("initialize the same namespace concurrently: %v", err)
		}
	}
	if err := namespace.Validate(identity); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{filepath.Dir(namespace.NamespaceDir), namespace.NamespaceDir} {
		info := pathsTestStat(t, path)
		if !info.IsDir() || info.Mode().Perm() != 0o700 {
			t.Errorf("%s mode = %s, want private directory", path, info.Mode())
		}
	}
	first := pathsTestStat(t, namespace.NamespaceManifest)
	if !first.Mode().IsRegular() || first.Mode().Perm() != 0o600 {
		t.Fatalf("manifest mode = %s, want private regular file", first.Mode())
	}
	if err := namespace.Initialize(identity); err != nil {
		t.Fatal(err)
	}
	pathsTestManifestUnchanged(t, namespace, first, expected)
}

func TestNamespaceValidatesCompleteManifest(t *testing.T) {
	for _, tc := range []struct {
		name   string
		modify func(expected string) string
		want   string
		valid  bool
	}{
		{"matching JSON with whitespace at size limit", func(raw string) string { return raw + strings.Repeat(" ", 65536-len(raw)) }, "", true},
		{"manifest exceeds size limit", func(raw string) string { return raw + strings.Repeat(" ", 65537-len(raw)) }, "runtime namespace manifest exceeds size limit", false},
		{"different identity", func(raw string) string { return strings.Replace(raw, `"inode":2`, `"inode":3`, 1) }, "runtime namespace identity collision", false},
		{"extra identity field", func(raw string) string { return `{"extra":true,` + raw[1:] }, "runtime namespace identity collision", false},
		{"trailing JSON value", func(raw string) string { return raw + " true" }, "", false},
		{"invalid UTF-8", func(raw string) string { return strings.Replace(raw, pathsTestInstance, "\xff", 1) }, "", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			namespace, identity, expected := pathsTestNamespace(t)
			pathsTestMkdir(t, filepath.Dir(namespace.NamespaceDir))
			pathsTestMkdir(t, namespace.NamespaceDir)
			winner := tc.modify(expected)
			if err := os.WriteFile(namespace.NamespaceManifest, []byte(winner), 0o600); err != nil {
				t.Fatal(err)
			}
			first := pathsTestStat(t, namespace.NamespaceManifest)
			for _, verify := range []func(storage.Identity) error{namespace.Validate, namespace.Initialize} {
				err := verify(identity)
				if tc.valid {
					if err != nil {
						t.Fatalf("matching manifest was rejected: %v", err)
					}
				} else if tc.want != "" {
					pathsTestError(t, err, tc.want)
				} else if err == nil {
					t.Fatal("malformed manifest passed validation")
				}
			}
			pathsTestManifestUnchanged(t, namespace, first, winner)
		})
	}
}

func TestNamespaceRejectsInsecureMetadata(t *testing.T) {
	for _, tc := range []struct {
		name string
		path func(Namespace) string
	}{
		{"root", func(ns Namespace) string { return filepath.Dir(ns.NamespaceDir) }},
		{"namespace", func(ns Namespace) string { return ns.NamespaceDir }},
		{"manifest", func(ns Namespace) string { return ns.NamespaceManifest }},
	} {
		t.Run(tc.name+" mode", func(t *testing.T) {
			namespace, identity, _ := pathsTestInitialized(t)
			path := tc.path(namespace)
			mode := pathsTestStat(t, path).Mode().Perm() | 0o040
			if err := os.Chmod(path, mode); err != nil {
				t.Fatal(err)
			}
			pathsTestError(t, namespace.Validate(identity), "runtime artifact ownership or permissions mismatch")
			pathsTestError(t, namespace.Initialize(identity), "runtime artifact ownership or permissions mismatch")
			if got := pathsTestStat(t, path).Mode().Perm(); got != mode {
				t.Fatalf("insecure mode changed to %o; expected rejection with mode %o intact", got, mode)
			}
		})
		t.Run(tc.name+" symlink", func(t *testing.T) {
			namespace, identity, manifest := pathsTestInitialized(t)
			path := tc.path(namespace)
			moved := path + ".moved"
			if err := os.Rename(path, moved); err != nil {
				t.Fatal(err)
			}
			if err := os.Symlink(moved, path); err != nil {
				t.Fatal(err)
			}
			pathsTestError(t, namespace.Validate(identity), "runtime artifact type mismatch")
			pathsTestError(t, namespace.Initialize(identity), "runtime artifact type mismatch")
			if got, err := os.Readlink(path); err != nil || got != moved {
				t.Fatalf("symlink changed after rejection: %q, %v", got, err)
			}
			if got, err := os.ReadFile(namespace.NamespaceManifest); err != nil || string(got) != manifest {
				t.Fatalf("symlink target manifest changed after refusal: %q, %v", got, err)
			}
		})
	}
	t.Run("manifest directory", func(t *testing.T) {
		namespace, identity, _ := pathsTestInitialized(t)
		if err := os.Remove(namespace.NamespaceManifest); err != nil {
			t.Fatal(err)
		}
		pathsTestMkdir(t, namespace.NamespaceManifest)
		pathsTestError(t, namespace.Validate(identity), "runtime artifact type mismatch")
		pathsTestError(t, namespace.Initialize(identity), "runtime artifact type mismatch")
	})
}

func TestPrivateMetadataRejectsDifferentOwner(t *testing.T) {
	namespace, _, _ := pathsTestInitialized(t)
	info := pathsTestStat(t, namespace.NamespaceManifest)
	if err := checkPrivateMetadata(info, os.Geteuid(), 0o600, false); err != nil {
		t.Fatal(err)
	}
	pathsTestError(t, checkPrivateMetadata(info, os.Geteuid()+1, 0o600, false), "runtime artifact ownership or permissions mismatch")
}

func pathsTestNamespace(t *testing.T) (Namespace, storage.Identity, string) {
	t.Helper()
	identity, canonical := pathsTestIdentity(t, filepath.Join(t.TempDir(), "registry.db"))
	namespace, err := ForDatabase(identity)
	if err != nil {
		t.Fatal(err)
	}
	return namespace, identity, canonical
}

func pathsTestInitialized(t *testing.T) (Namespace, storage.Identity, string) {
	t.Helper()
	namespace, identity, canonical := pathsTestNamespace(t)
	if err := namespace.Initialize(identity); err != nil {
		t.Fatal(err)
	}
	return namespace, identity, canonical
}

func pathsTestIdentity(t *testing.T, path string) (storage.Identity, string) {
	t.Helper()
	canonical := fmt.Sprintf(`{"canonical_path":%q,"device":1,"inode":2,"instance_id":%q}`, path, pathsTestInstance)
	return pathsTestDecode(t, canonical), canonical
}

func pathsTestDecode(t *testing.T, raw string) storage.Identity {
	t.Helper()
	identity, err := storage.DecodeIdentity(raw)
	if err != nil {
		t.Fatal(err)
	}
	return identity
}

func pathsTestMkdir(t *testing.T, path string) {
	t.Helper()
	if err := os.Mkdir(path, 0o700); err != nil {
		t.Fatal(err)
	}
}

func pathsTestStat(t *testing.T, path string) os.FileInfo {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	return info
}

func pathsTestManifestUnchanged(t *testing.T, namespace Namespace, initial os.FileInfo, want string) {
	t.Helper()
	if !os.SameFile(initial, pathsTestStat(t, namespace.NamespaceManifest)) {
		t.Fatal("manifest inode changed")
	}
	if got, err := os.ReadFile(namespace.NamespaceManifest); err != nil || string(got) != want {
		t.Fatalf("manifest read %d bytes, %v; want the original %d bytes", len(got), err, len(want))
	}
	if entries, err := os.ReadDir(namespace.NamespaceDir); err != nil || len(entries) != 1 || entries[0].Name() != "identity.json" {
		t.Fatalf("namespace entries = %v, %v; want only identity.json", entries, err)
	}
}

func pathsTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
