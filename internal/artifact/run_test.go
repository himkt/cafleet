//go:build darwin || linux

package artifact

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestCreateRunArtifactsRecordsPrivateDirectoryAndLock(t *testing.T) {
	conn, initial := runArtifactTestFixture(t)
	artifacts, run := runArtifactTestCreate(t, conn, initial.RunID)
	paths := artifacts.Paths
	if paths.RunDir == initial.RuntimePath || run.RuntimePath != paths.RunDir || run.Owner() != initial.Owner() {
		t.Fatalf("allocation changed unexpected run fields or kept pending path: %+v", run)
	}
	for _, want := range []struct {
		path string
		mode os.FileMode
		raw  json.RawMessage
	}{
		{paths.RunDir, os.ModeDir | 0o700, run.RuntimeDirIdentityJSON},
		{paths.OwnerLock, 0o600, run.RunLockIdentityJSON},
	} {
		info, err := os.Lstat(want.path)
		if err != nil || info.Mode() != want.mode {
			t.Fatalf("private artifact %s = %v, %v; want mode %s", want.path, info, err, want.mode)
		}
		stat, ok := info.Sys().(*syscall.Stat_t)
		if !ok || int(stat.Uid) != os.Geteuid() {
			t.Fatalf("private artifact %s has unexpected metadata: %v", want.path, info.Sys())
		}
		var got map[string]uint64
		if err := json.Unmarshal(want.raw, &got); err != nil || len(got) != 2 || got["device"] != uint64(stat.Dev) || got["inode"] != uint64(stat.Ino) {
			t.Fatalf("recorded identity for %s = %s, %v; want device %d inode %d", want.path, want.raw, err, stat.Dev, stat.Ino)
		}
	}
	if got, err := ValidateRunPaths(conn, run); err != nil || got != paths {
		t.Fatalf("validate allocation = %+v, %v; want %+v", got, err, paths)
	}
	fromRun, err := RunArtifactsFromRun(conn, run)
	if err != nil || fromRun == nil || fromRun.Paths != paths {
		t.Fatalf("restore run artifacts = %+v, %v; want %+v", fromRun, err, paths)
	}
	if entries, err := os.ReadDir(paths.RunDir); err != nil || len(entries) != 1 || entries[0].Name() != "owner.lock" {
		t.Fatalf("new run directory = %v, %v; want owner.lock only", entries, err)
	}
}

func TestCreateRunArtifactsRefusesCollisionAndLostAllocationClaim(t *testing.T) {
	t.Run("existing allocation", func(t *testing.T) {
		conn, initial := runArtifactTestFixture(t)
		artifacts, recorded := runArtifactTestCreate(t, conn, initial.RunID)
		if _, err := CreateRunArtifacts(conn, initial.RunID, time.Now().Add(5*time.Second)); err == nil || !strings.Contains(err.Error(), "runtime directory requires exclusive allocation or explicit recovery") {
			t.Fatalf("existing allocation was reused: %v", err)
		}
		current := runArtifactTestRead(t, conn, initial.RunID)
		if !reflect.DeepEqual(current, recorded) {
			t.Fatalf("collision changed run from %+v to %+v", recorded, current)
		}
		if got, err := ValidateRunPaths(conn, recorded); err != nil || got != artifacts.Paths {
			t.Fatalf("collision changed artifact paths: %+v, %v", got, err)
		}
	})
	t.Run("allocation claim lost", func(t *testing.T) {
		conn, initial := runArtifactTestFixture(t)
		runArtifactTestExec(t, conn, `CREATE TEMP TRIGGER reject_allocation BEFORE UPDATE OF runtime_path ON member_runs
			BEGIN SELECT RAISE(IGNORE); END`)
		_, err := CreateRunArtifacts(conn, initial.RunID, time.Now().Add(5*time.Second))
		runArtifactTestError(t, err, "artifact ownership changed during allocation")
		if got := runArtifactTestRead(t, conn, initial.RunID); !conn.GetAutocommit() || !reflect.DeepEqual(got, initial) {
			t.Fatalf("failed claim changed run: %+v, autocommit=%t", got, conn.GetAutocommit())
		}
		paths, err := ForRun(initial.DatabaseIdentity, initial.RunID)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := os.Lstat(paths.OwnerLock); err != nil {
			t.Fatalf("failed claim must leave the allocated artifacts for recovery: %v", err)
		}
	})
}

func TestCreateRunArtifactsRequiresPendingCreator(t *testing.T) {
	for _, assignment := range []string{"owner_kind='runner'", "status='exited'"} {
		t.Run(assignment, func(t *testing.T) {
			conn, initial := runArtifactTestFixture(t)
			runArtifactTestExec(t, conn, "UPDATE member_runs SET "+assignment)
			_, err := CreateRunArtifacts(conn, initial.RunID, time.Now().Add(5*time.Second))
			runArtifactTestError(t, err, "artifact allocation requires the pending creator")
			paths, err := ForRun(initial.DatabaseIdentity, initial.RunID)
			if err != nil {
				t.Fatal(err)
			}
			if _, err := os.Lstat(paths.NamespaceDir); !os.IsNotExist(err) {
				t.Fatalf("rejected allocation created namespace: %v", err)
			}
		})
	}
}

func TestValidateRunPathsRejectsRegistryAndInodeChanges(t *testing.T) {
	for _, target := range []string{"registry path", "directory", "lock", "lock mode"} {
		t.Run(target, func(t *testing.T) {
			conn, initial := runArtifactTestFixture(t)
			artifacts, recorded := runArtifactTestCreate(t, conn, initial.RunID)
			paths := artifacts.Paths
			const changed = "runtime directory or owner lock identity changed; explicit recovery required"
			want := changed
			switch target {
			case "registry path":
				runArtifactTestExec(t, conn, "UPDATE member_runs SET runtime_path="+sqlite3.Quote(paths.RunDir+"-elsewhere"))
				recorded = runArtifactTestRead(t, conn, initial.RunID)
				want = "runtime registry path mismatch"
			case "directory":
				old := paths.RunDir + "-retained"
				if err := os.Rename(paths.RunDir, old); err != nil {
					t.Fatal(err)
				}
				if err := os.Mkdir(paths.RunDir, 0o700); err != nil {
					t.Fatal(err)
				}
				if err := os.Link(filepath.Join(old, "owner.lock"), paths.OwnerLock); err != nil {
					t.Fatal(err)
				}
			case "lock":
				if err := os.Rename(paths.OwnerLock, paths.OwnerLock+"-retained"); err != nil {
					t.Fatal(err)
				}
				runArtifactTestWrite(t, paths.OwnerLock, nil)
			case "lock mode":
				if err := os.Chmod(paths.OwnerLock, 0o640); err != nil {
					t.Fatal(err)
				}
				want = "runtime artifact ownership or permissions mismatch"
			}
			_, err := ValidateRunPaths(conn, recorded)
			runArtifactTestError(t, err, want)
		})
	}
}

func TestLaunchDescriptorRoundTripAndInclusiveLoadLimit(t *testing.T) {
	conn, initial := runArtifactTestFixture(t)
	artifacts, run := runArtifactTestCreate(t, conn, initial.RunID)
	descriptor := runArtifactTestDescriptor(t, artifacts, run)
	path := artifacts.Paths.Descriptor
	data := runArtifactTestReadFile(t, path)
	if info, err := os.Lstat(path); err != nil || info.Mode() != 0o600 {
		t.Fatalf("descriptor = %v, %v; want regular 0600 file", info, err)
	}
	want := fmt.Sprintf(`{"identity":{"database_identity_json":%s,"fleet_id":1,"member_id":2,"director_member_id":1,"run_id":%d,"owner_epoch":1,"launch_nonce":%q},"spawn":{"argv":["fixture","","雪"],"cwd":%q,"environment":[["EMPTY",""],["VAR","two words"]],"size":{"rows":24,"cols":80}}}`, run.DatabaseIdentityJSON, run.RunID, run.LaunchNonce, descriptor.Spawn.Cwd)
	if string(data) != want {
		t.Fatalf("written descriptor = %s; want canonical encoding %s", data, want)
	}
	if err := artifacts.WriteDescriptor(descriptor); err == nil {
		t.Fatal("descriptor write overwrote the existing launch file")
	}
	if after := runArtifactTestReadFile(t, path); !bytes.Equal(after, data) {
		t.Fatal("second write changed the original descriptor")
	}
	const limit = 1024 * 1024
	exact := append(data, bytes.Repeat([]byte(" "), limit-len(data))...)
	runArtifactTestWrite(t, path, exact)
	if got, err := LoadDescriptor(conn, path); err != nil || !reflect.DeepEqual(got, descriptor) {
		t.Fatalf("load descriptor at exact limit = %+v, %v; want %+v", got, err, descriptor)
	}
	runArtifactTestWrite(t, path, append(exact, ' '))
	_, err := LoadDescriptor(conn, path)
	runArtifactTestError(t, err, "launch descriptor exceeds private size limit")
}

func TestDescriptorLoadRejectsUntrustedPathSchemaAndIdentity(t *testing.T) {
	conn, initial := runArtifactTestFixture(t)
	artifacts, run := runArtifactTestCreate(t, conn, initial.RunID)
	runArtifactTestDescriptor(t, artifacts, run)
	path := artifacts.Paths.Descriptor
	data := string(runArtifactTestReadFile(t, path))
	for _, tc := range []struct{ name, bytes, want string }{
		{"malformed", `{"spawn":`, "malformed launch descriptor"},
		{"unknown field", `{"extra":false,` + data[1:], "malformed launch descriptor"},
		{"unknown identity field", strings.Replace(data, `"identity":{`, `"identity":{"extra":false,`, 1), "malformed launch descriptor"},
		{"malformed environment pair", strings.Replace(data, `["EMPTY",""]`, `["EMPTY"]`, 1), "malformed launch descriptor"},
		{"stale epoch", strings.Replace(data, `"owner_epoch":1`, `"owner_epoch":2`, 1), "launch descriptor identity mismatch"},
		{"wrong nonce", strings.Replace(data, run.LaunchNonce, strings.Repeat("b", 64), 1), "launch descriptor identity mismatch"},
		{"invalid spawn", strings.Replace(data, `["fixture","","雪"]`, `[]`, 1), "native argv requires an executable"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			runArtifactTestWrite(t, path, []byte(tc.bytes))
			_, err := LoadDescriptor(conn, path)
			runArtifactTestError(t, err, tc.want)
		})
	}
	runArtifactTestWrite(t, path, []byte(data))
	_, err := LoadDescriptor(conn, "launch.json")
	runArtifactTestError(t, err, "absolute runner descriptor path required")
	other := path + ".copy"
	runArtifactTestWrite(t, other, []byte(data))
	_, err = LoadDescriptor(conn, other)
	runArtifactTestError(t, err, "runner descriptor was not allocated for this run")
	runArtifactTestExec(t, conn, "UPDATE member_runs SET owner_kind='runner'")
	_, err = LoadDescriptor(conn, path)
	runArtifactTestError(t, err, "launch descriptor identity mismatch")
}

func TestRunArtifactsRejectReplacedDatabaseWithSameInstance(t *testing.T) {
	conn, initial := runArtifactTestFixture(t)
	artifacts, run := runArtifactTestCreate(t, conn, initial.RunID)
	runArtifactTestDescriptor(t, artifacts, run)
	path := run.DatabaseIdentity.CanonicalPath()
	replacement := filepath.Join(filepath.Dir(path), "replacement.db")
	runArtifactTestExec(t, conn, "VACUUM INTO "+sqlite3.Quote(replacement))
	if err := os.Rename(path, path+".retained"); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(replacement, path); err != nil {
		t.Fatal(err)
	}
	if paths, err := ValidateRunPaths(conn, run); err == nil {
		t.Errorf("displaced database authorized the recorded artifacts: %+v", paths)
	}
	if descriptor, err := LoadDescriptor(conn, artifacts.Paths.Descriptor); err == nil {
		t.Errorf("displaced database authorized a launch descriptor: %+v", descriptor)
	}
	if _, err := os.Lstat(artifacts.Paths.Descriptor); err != nil {
		t.Fatalf("refusal changed the launch file: %v", err)
	}
}

func TestNewLaunchDescriptorValidatesSpawn(t *testing.T) {
	_, run := runArtifactTestFixture(t)
	for _, tc := range []struct {
		name   string
		change func(*SpawnSpec)
		want   string
	}{
		{"empty argv", func(s *SpawnSpec) { s.Argv = nil }, "native argv requires an executable"},
		{"empty executable", func(s *SpawnSpec) { s.Argv[0] = "" }, "native argv requires an executable"},
		{"NUL argument", func(s *SpawnSpec) { s.Argv[1] = "x\x00y" }, "native argv contains a NUL"},
		{"relative cwd", func(s *SpawnSpec) { s.Cwd = "." }, "native cwd must be an existing absolute directory"},
		{"missing cwd", func(s *SpawnSpec) { s.Cwd = filepath.Join(s.Cwd, "missing") }, "native cwd must be an existing absolute directory"},
		{"invalid environment key", func(s *SpawnSpec) { s.Environment[0][0] = "X=Y" }, "invalid native environment override"},
		{"NUL environment value", func(s *SpawnSpec) { s.Environment[0][1] = "x\x00y" }, "invalid native environment override"},
		{"zero columns", func(s *SpawnSpec) { s.Size.Cols = 0 }, "terminal dimensions must be positive"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			spawn := runArtifactTestSpawn(t.TempDir())
			tc.change(&spawn)
			_, err := NewLaunchDescriptor(run, spawn)
			runArtifactTestError(t, err, tc.want)
		})
	}
}

func TestRunArtifactsCleanupRespectsDescriptorOwnership(t *testing.T) {
	t.Run("cleanup only for the writing object", func(t *testing.T) {
		conn, initial := runArtifactTestFixture(t)
		artifacts, run := runArtifactTestCreate(t, conn, initial.RunID)
		runArtifactTestDescriptor(t, artifacts, run)
		path := artifacts.Paths.Descriptor
		other, err := RunArtifactsFromRun(conn, run)
		if err != nil {
			t.Fatal(err)
		}
		if err := other.Close(); err != nil {
			t.Fatal(err)
		}
		if _, err := os.Lstat(path); err != nil {
			t.Fatalf("closing an observer removed the descriptor: %v", err)
		}
		if err := artifacts.Close(); err != nil {
			t.Fatal(err)
		}
		if _, err := os.Lstat(path); !os.IsNotExist(err) {
			t.Fatalf("owner cleanup left the descriptor: %v", err)
		}
		if err := artifacts.RemoveDescriptor(); err != nil {
			t.Fatalf("absent descriptor should be an idempotent removal: %v", err)
		}
		if _, err := ValidateRunPaths(conn, run); err != nil {
			t.Fatalf("removal changed the run directory or lock: %v", err)
		}
	})
	t.Run("private replacement is preserved", func(t *testing.T) {
		conn, initial := runArtifactTestFixture(t)
		artifacts, run := runArtifactTestCreate(t, conn, initial.RunID)
		runArtifactTestDescriptor(t, artifacts, run)
		path := artifacts.Paths.Descriptor
		if err := os.Rename(path, path+".retained"); err != nil {
			t.Fatal(err)
		}
		runArtifactTestWrite(t, path, []byte("replacement"))
		runArtifactTestError(t, artifacts.RemoveDescriptor(), "descriptor identity changed before unlink")
		if got := string(runArtifactTestReadFile(t, path)); got != "replacement" {
			t.Fatalf("replacement changed to %q", got)
		}
	})
}

func runArtifactTestFixture(t *testing.T) (*sqlite3.Conn, broker.RunRecord) {
	t.Helper()
	root, err := os.MkdirTemp("/tmp", "cafleet-run-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(root); err != nil {
			t.Error(err)
		}
	})
	canonical, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Open(filepath.Join(canonical, "registry.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	if err := storage.Initialize(conn); err != nil {
		t.Fatal(err)
	}
	runArtifactTestExec(t, conn, `INSERT INTO fleets(fleet_id,name,created_at) VALUES (1,'fixture','2026-12-19T12:00:00.000000+00:00');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
		 (1,1,'Director','active','2026-12-19T12:00:00.000000+00:00'),
		 (2,1,'Member','active','2026-12-19T12:00:00.000000+00:00');
		UPDATE fleets SET director_member_id=1 WHERE fleet_id=1`)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	database, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	owner, err := host.InspectProcess(os.Getpid())
	if err != nil || owner == nil || owner.Zombie {
		t.Fatalf("inspect fixture owner: %+v, %v", owner, err)
	}
	run, err := broker.InsertRun(conn, broker.NewRun{
		FleetID: 1, DirectorMemberID: 1, MemberID: 2, Backend: "codex", ResolvedMode: "approve-for-me",
		DatabaseIdentityJSON: string(database), LaunchNonce: strings.Repeat("a", 64), RuntimePath: filepath.Join(canonical, "pending"),
		OwnerPID: int64(owner.Identity.PID), OwnerStartIdentity: owner.Identity.StartIdentity,
	})
	if err != nil {
		t.Fatal(err)
	}
	return conn, run
}

func runArtifactTestCreate(t *testing.T, conn *sqlite3.Conn, id int64) (*RunArtifacts, broker.RunRecord) {
	t.Helper()
	artifacts, err := CreateRunArtifacts(conn, id, time.Now().Add(5*time.Second))
	if err != nil || artifacts == nil {
		t.Fatalf("allocate run artifacts: %+v, %v", artifacts, err)
	}
	return artifacts, runArtifactTestRead(t, conn, id)
}

func runArtifactTestRead(t *testing.T, conn *sqlite3.Conn, id int64) broker.RunRecord {
	t.Helper()
	run, err := broker.GetRun(conn, id)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

func runArtifactTestDescriptor(t *testing.T, artifacts *RunArtifacts, run broker.RunRecord) LaunchDescriptor {
	t.Helper()
	descriptor, err := NewLaunchDescriptor(run, runArtifactTestSpawn(filepath.Dir(run.DatabaseIdentity.CanonicalPath())))
	if err != nil {
		t.Fatal(err)
	}
	if err := artifacts.WriteDescriptor(descriptor); err != nil {
		t.Fatal(err)
	}
	return descriptor
}

func runArtifactTestSpawn(cwd string) SpawnSpec {
	return SpawnSpec{
		Argv: []string{"fixture", "", "雪"}, Cwd: cwd,
		Environment: [][2]string{{"EMPTY", ""}, {"VAR", "two words"}}, Size: TerminalSize{Rows: 24, Cols: 80},
	}
}

func runArtifactTestReadFile(t *testing.T, path string) []byte {
	t.Helper()
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return got
}

func runArtifactTestWrite(t *testing.T, path string, data []byte) {
	t.Helper()
	if err := os.WriteFile(path, data, 0o600); err != nil {
		t.Fatal(err)
	}
}

func runArtifactTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func runArtifactTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v, want %q", err, want)
	}
}
