//go:build darwin || linux

package artifact

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

const lockTestDescriptorLimit = 1024 * 1024

func TestRunLockFencesOtherProcessesUntilTheHolderCloses(t *testing.T) {
	f := newLockTestFixture(t)
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, executable, "-test.run=^TestRunLockProcessPeer$")
	cmd.Dir = filepath.Dir(f.database)
	cmd.Env = []string{"CAFLEET_TEST_ARTIFACT_LOCK_DB=" + f.database}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	waited := false
	defer func() {
		if !waited {
			cancel()
			cmd.Wait()
		}
	}()
	if got, err := bufio.NewReader(stdout).ReadString('\n'); err != nil || got != "lock acquired\n" {
		cancel()
		waitErr := cmd.Wait()
		waited = true
		t.Fatalf("wait for lock peer: stdout=%q stderr=%q error=%v exit=%v", got, stderr.String(), err, waitErr)
	}
	if lock, err := AcquireRunLock(f.conn, f.run.Owner()); lock != nil || err != nil {
		if lock != nil {
			lock.Close()
		}
		t.Fatalf("contended lock=%v error=%v", lock, err)
	}
	if lock, loss, err := AcquireRecoveryLock(f.conn, f.run.Owner()); lock != nil || loss != nil || err != nil {
		if lock != nil {
			lock.Close()
		}
		t.Fatalf("contended recovery lock=%v loss=%+v error=%v", lock, loss, err)
	}
	if err := stdin.Close(); err != nil {
		t.Fatal(err)
	}
	if err := cmd.Wait(); err != nil {
		waited = true
		t.Fatalf("lock peer: %v, stderr=%s", err, stderr.String())
	}
	waited = true
	lock, loss, err := AcquireRecoveryLock(f.conn, f.run.Owner())
	if lock == nil || loss != nil || err != nil {
		t.Fatalf("released recovery lock=%v loss=%+v error=%v", lock, loss, err)
	}
	defer lockTestClose(t, lock)
	if err := lock.Validate(f.conn, f.run.Owner()); err != nil {
		t.Fatal(err)
	}
}

func TestRunLockProcessPeer(t *testing.T) {
	path := os.Getenv("CAFLEET_TEST_ARTIFACT_LOCK_DB")
	if path == "" {
		return
	}
	cwd, err := os.Getwd()
	if err != nil || !filepath.IsAbs(path) || path != filepath.Join(cwd, "lock.db") || !strings.HasPrefix(filepath.Base(cwd), "cafleet-lock-") {
		t.Fatalf("invalid private lock fixture: cwd=%q path=%q error=%v", cwd, path, err)
	}
	conn, err := storage.Invocation(path, lockTestDeadline())
	if err != nil {
		t.Fatal(err)
	}
	defer lockTestClose(t, conn)
	run := lockTestReadRun(t, conn)
	lock, err := AcquireRunLock(conn, run.Owner())
	if err != nil || lock == nil {
		t.Fatalf("peer lock=%v error=%v", lock, err)
	}
	defer lockTestClose(t, lock)
	fmt.Println("lock acquired")
	if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
		t.Fatal(err)
	}
}

func TestRunLockRetainsOriginalInodeAndRejectsItsReplacement(t *testing.T) {
	f := newLockTestFixture(t)
	lock := f.acquire(t)
	displaced := f.paths.OwnerLock + ".original"
	lockTestRename(t, f.paths.OwnerLock, displaced)
	lockTestWrite(t, f.paths.OwnerLock, nil)
	if err := lock.Validate(f.conn, f.run.Owner()); err == nil {
		t.Fatal("held open lock validated against a replaced pathname")
	}
	if replacement, err := AcquireRunLock(f.conn, f.run.Owner()); err == nil || replacement != nil {
		if replacement != nil {
			replacement.Close()
		}
		t.Fatalf("replacement lock=%v error=%v", replacement, err)
	}
	original, err := os.OpenFile(displaced, os.O_RDWR, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer lockTestClose(t, original)
	if err := unix.Flock(int(original.Fd()), unix.LOCK_EX|unix.LOCK_NB); !errors.Is(err, unix.EWOULDBLOCK) {
		t.Fatalf("original inode was no longer exclusively held: %v", err)
	}
	if got := lockTestReadRun(t, f.conn).Owner(); got != f.run.Owner() {
		t.Fatalf("lock substitution changed registry owner: %+v", got)
	}
}

func TestRunLockRejectsAStaleOwnerAndAReplacedDatabase(t *testing.T) {
	t.Run("owner epoch", func(t *testing.T) {
		f := newLockTestFixture(t)
		lock := f.acquire(t)
		lockTestExec(t, f.conn, "UPDATE member_runs SET owner_epoch=3 WHERE run_id=21")
		if err := lock.Validate(f.conn, f.run.Owner()); err == nil || !strings.Contains(err.Error(), "stale") {
			t.Fatalf("stale owner validation error=%v", err)
		}
		if err := lock.Validate(f.conn, lockTestReadRun(t, f.conn).Owner()); err != nil {
			t.Fatalf("current owner could not validate the same lock: %v", err)
		}
	})
	t.Run("byte-identical file at same database path", func(t *testing.T) {
		f := newLockTestFixture(t)
		lock := f.acquire(t)
		body, err := os.ReadFile(f.database)
		if err != nil {
			t.Fatal(err)
		}
		lockTestRename(t, f.database, f.database+".original")
		lockTestWrite(t, f.database, body)
		if err := lock.Validate(f.conn, f.run.Owner()); err == nil {
			t.Fatal("open connection validated after its database pathname was replaced")
		}
		copy, err := storage.Invocation(f.database, lockTestDeadline())
		if err != nil {
			t.Fatal(err)
		}
		defer lockTestClose(t, copy)
		if replacement, loss, err := AcquireRecoveryLock(copy, f.run.Owner()); err == nil || replacement != nil || loss != nil {
			if replacement != nil {
				replacement.Close()
			}
			t.Fatalf("replacement database lock=%v loss=%+v error=%v", replacement, loss, err)
		}
	})
}

func TestRecoveryPathsDistinguishesLossFromInvalidArtifacts(t *testing.T) {
	for _, tc := range []struct {
		name, detail string
		kind         ArtifactLossKind
		mutate       func(*testing.T, lockTestFixture) string
	}{
		{"missing directory", "", DirectoryMissing, func(t *testing.T, f lockTestFixture) string {
			lockTestRename(t, f.paths.RunDir, f.paths.RunDir+".original")
			return ""
		}},
		{"replaced directory", "", DirectoryReplaced, func(t *testing.T, f lockTestFixture) string {
			lockTestRename(t, f.paths.RunDir, f.paths.RunDir+".original")
			if err := os.Mkdir(f.paths.RunDir, 0o700); err != nil {
				t.Fatal(err)
			}
			return f.paths.RunDir
		}},
		{"missing owner lock", "", LockMissing, func(t *testing.T, f lockTestFixture) string {
			lockTestRemove(t, f.paths.OwnerLock)
			return ""
		}},
		{"replaced owner lock", "", LockReplaced, func(t *testing.T, f lockTestFixture) string {
			lockTestRename(t, f.paths.OwnerLock, f.paths.OwnerLock+".original")
			lockTestWrite(t, f.paths.OwnerLock, nil)
			return f.paths.OwnerLock
		}},
		{"wrong lock mode", "runtime artifact ownership or permissions mismatch", "", func(t *testing.T, f lockTestFixture) string {
			if err := os.Chmod(f.paths.OwnerLock, 0o644); err != nil {
				t.Fatal(err)
			}
			return ""
		}},
		{"symlink lock", "runtime artifact type mismatch", "", func(t *testing.T, f lockTestFixture) string {
			original := f.paths.OwnerLock + ".original"
			lockTestRename(t, f.paths.OwnerLock, original)
			if err := os.Symlink(original, f.paths.OwnerLock); err != nil {
				t.Fatal(err)
			}
			return ""
		}},
		{"unrecorded directory", "runtime recovery requires a recorded directory identity", "", func(t *testing.T, f lockTestFixture) string {
			lockTestExec(t, f.conn, "UPDATE member_runs SET runtime_dir_identity_json=NULL WHERE run_id=21")
			return ""
		}},
		{"unrecorded owner lock", "runtime recovery requires a recorded lock identity", "", func(t *testing.T, f lockTestFixture) string {
			lockTestExec(t, f.conn, "UPDATE member_runs SET run_lock_identity_json=NULL WHERE run_id=21")
			return ""
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newLockTestFixture(t)
			paths, loss, err := RecoveryPaths(f.conn, f.run)
			if err != nil || loss != nil || paths != f.paths {
				t.Fatalf("intact recovery paths=%+v loss=%+v error=%v", paths, loss, err)
			}
			path := tc.mutate(t, f)
			_, loss, err = RecoveryPaths(f.conn, lockTestReadRun(t, f.conn))
			if tc.detail != "" {
				lockTestError(t, err, tc.detail)
				if loss != nil {
					t.Fatalf("invalid metadata returned an artifact loss: %+v", loss)
				}
				return
			}
			lockTestLoss(t, loss, err, tc.kind, path)
			lock, loss, err := AcquireRecoveryLock(f.conn, f.run.Owner())
			if lock != nil {
				lockTestClose(t, lock)
				t.Fatal("recovery acquired a replacement or absent artifact")
			}
			lockTestLoss(t, loss, err, tc.kind, path)
		})
	}
}

func TestRecoveryDescriptorBindsSizeAndLaunchEpoch(t *testing.T) {
	for _, tc := range []struct {
		name, detail string
		epoch        int64
		size         int
	}{
		{"exact limit and prior owner", "", 1, lockTestDescriptorLimit},
		{"one byte over limit", "launch descriptor exceeds private size limit", 2, lockTestDescriptorLimit + 1},
		{"future owner", "launch descriptor identity mismatch", 3, 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newLockTestFixture(t)
			lock := f.acquire(t)
			body := f.descriptor(t, tc.epoch)
			if tc.size != 0 {
				body = append(body, bytes.Repeat([]byte{' '}, tc.size-len(body))...)
			}
			lockTestWrite(t, f.paths.Descriptor, body)
			pinned, err := PinRecoveryDescriptor(f.conn, f.run, lock, lockTestDeadline())
			if pinned != nil {
				defer lockTestClose(t, pinned)
			}
			if tc.detail == "" {
				if err != nil || pinned == nil {
					t.Fatalf("pin exact-limit descriptor from prior owner: %v", err)
				}
			} else {
				lockTestError(t, err, tc.detail)
				if pinned != nil {
					t.Fatal("invalid descriptor returned a pin")
				}
			}
			lockTestBytes(t, f.paths.Descriptor, body)
		})
	}
}

func TestRecoveryDescriptorUnlinksOnlyThePinnedObjectAndBytes(t *testing.T) {
	for _, tc := range []struct {
		name, detail string
		initial      bool
		wantUnlink   bool
		preserve     bool
	}{
		{"unchanged", "", true, true, false},
		{"already gone", "", true, false, false},
		{"appeared after absent pin", "descriptor appeared after absence was pinned", false, false, true},
		{"changed bytes on same inode", "descriptor content changed before unlink", true, false, true},
		{"identical bytes on new inode", "descriptor identity changed before unlink", true, false, true},
		{"unlink did not remove file", "descriptor remains after unlink", true, true, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newLockTestFixture(t)
			lock := f.acquire(t)
			body := f.descriptor(t, f.run.OwnerEpoch)
			if tc.initial {
				lockTestWrite(t, f.paths.Descriptor, body)
			}
			deadline := lockTestDeadline()
			pinned, err := PinRecoveryDescriptor(f.conn, f.run, lock, deadline)
			if err != nil || pinned == nil {
				t.Fatalf("pin descriptor: %v", err)
			}
			defer lockTestClose(t, pinned)
			switch tc.name {
			case "already gone":
				lockTestRemove(t, f.paths.Descriptor)
			case "appeared after absent pin":
				lockTestWrite(t, f.paths.Descriptor, body)
			case "changed bytes on same inode":
				body = append(body, '\n')
				lockTestWrite(t, f.paths.Descriptor, body)
			case "identical bytes on new inode":
				lockTestRename(t, f.paths.Descriptor, f.paths.Descriptor+".original")
				lockTestWrite(t, f.paths.Descriptor, body)
			}
			called := false
			err = pinned.Remove(f.conn, f.run, lock, deadline, func(path string, until time.Time) error {
				if called || !tc.wantUnlink || path != f.paths.Descriptor || !until.Equal(deadline) {
					t.Fatalf("unexpected descriptor unlink %q with deadline %v (already called=%t)", path, until, called)
				}
				called = true
				if tc.preserve {
					return nil
				}
				return os.Remove(path)
			})
			lockTestError(t, err, tc.detail)
			if called != tc.wantUnlink {
				t.Fatalf("unlink called=%t, want %t", called, tc.wantUnlink)
			}
			if tc.preserve {
				lockTestBytes(t, f.paths.Descriptor, body)
			} else if _, err := os.Lstat(f.paths.Descriptor); !errors.Is(err, os.ErrNotExist) {
				t.Fatalf("descriptor remains after removal: %v", err)
			}
		})
	}
}

func TestRecoveryDescriptorRejectsForeignOrChangedRuntimeOwner(t *testing.T) {
	f := newLockTestFixture(t)
	lock := f.acquire(t)
	body := f.descriptor(t, f.run.OwnerEpoch)
	lockTestWrite(t, f.paths.Descriptor, body)
	deadline := lockTestDeadline()
	pinned, err := PinRecoveryDescriptor(f.conn, f.run, lock, deadline)
	if err != nil || pinned == nil {
		t.Fatalf("pin descriptor: %v", err)
	}
	defer lockTestClose(t, pinned)
	lockTestExec(t, f.conn, "UPDATE member_runs SET owner_pid=2147483647,owner_start_identity='foreign-owner' WHERE run_id=21")
	if pin, err := PinRecoveryDescriptor(f.conn, lockTestReadRun(t, f.conn), lock, deadline); err == nil || pin != nil {
		if pin != nil {
			lockTestClose(t, pin)
		}
		t.Fatalf("foreign process pin=%v error=%v", pin, err)
	}
	lockTestError(t, pinned.Remove(f.conn, f.run, lock, deadline, func(string, time.Time) error {
		t.Fatal("stale owner attempted to unlink descriptor")
		return nil
	}), "descriptor runtime ownership changed")
	lockTestBytes(t, f.paths.Descriptor, body)
}

type lockTestFixture struct {
	conn     *sqlite3.Conn
	database string
	run      broker.RunRecord
	paths    Paths
}

func newLockTestFixture(t *testing.T) lockTestFixture {
	t.Helper()
	// Keep the complete derived control socket path within sockaddr_un's platform limit.
	dir, err := os.MkdirTemp("/tmp", "cafleet-lock-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	root, err := filepath.EvalSymlinks(dir)
	if err != nil {
		t.Fatal(err)
	}
	database := filepath.Join(root, "lock.db")
	if _, err := storage.Prepare(database); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(database, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { lockTestClose(t, conn) })
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	data, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	paths, err := ForRun(identity, 21)
	if err != nil {
		t.Fatal(err)
	}
	process, err := host.InspectProcess(os.Getpid())
	if err != nil || process == nil {
		t.Fatalf("current process identity: %v", err)
	}
	lockTestExec(t, conn, fmt.Sprintf(`
		INSERT INTO fleets (fleet_id,name,created_at) VALUES (1,'Fixture','2026-01-01T00:00:00Z');
		INSERT INTO members (member_id,fleet_id,name,status,registered_at) VALUES
			(11,1,'Director','active','2026-01-01T00:00:00Z'),(12,1,'Member','active','2026-01-01T00:00:00Z');
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_runs (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,
			runtime_path,resolved_mode,status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
		VALUES (21,12,1,11,'codex',%s,lower(hex(zeroblob(32))),%s,'approve-for-me','starting',2,'creator',%d,%s,'incomplete');`,
		sqlite3.Quote(string(data)), sqlite3.Quote(paths.RunDir), process.Identity.PID, sqlite3.Quote(process.Identity.StartIdentity)))
	artifacts, err := CreateRunArtifacts(conn, 21, lockTestDeadline())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { lockTestClose(t, artifacts) })
	return lockTestFixture{conn: conn, database: database, run: lockTestReadRun(t, conn), paths: artifacts.Paths}
}

func (f lockTestFixture) acquire(t *testing.T) *RunLock {
	t.Helper()
	lock, err := AcquireRunLock(f.conn, f.run.Owner())
	if err != nil || lock == nil {
		t.Fatalf("acquire owner lock: %v", err)
	}
	t.Cleanup(func() { lockTestClose(t, lock) })
	return lock
}

func (f lockTestFixture) descriptor(t *testing.T, epoch int64) []byte {
	t.Helper()
	descriptor, err := NewLaunchDescriptor(f.run, SpawnSpec{
		Argv: []string{"/bin/cat"}, Cwd: filepath.Dir(f.database), Environment: [][2]string{}, Size: TerminalSize{Rows: 24, Cols: 80},
	})
	if err != nil {
		t.Fatal(err)
	}
	descriptor.Identity.OwnerEpoch = epoch
	body, err := json.Marshal(descriptor)
	if err != nil {
		t.Fatal(err)
	}
	return body
}

func lockTestLoss(t *testing.T, loss *ArtifactLoss, err error, kind ArtifactLossKind, path string) {
	t.Helper()
	if err != nil || loss == nil || loss.Kind != kind {
		t.Fatalf("artifact loss=%+v error=%v, want %s", loss, err, kind)
	}
	if path == "" {
		if len(loss.Identity) != 0 {
			t.Fatalf("absent artifact has identity %s", loss.Identity)
		}
		return
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatal("replacement is missing device/inode metadata")
	}
	var identity struct{ Device, Inode uint64 }
	if err := json.Unmarshal(loss.Identity, &identity); err != nil || identity.Device != uint64(stat.Dev) || identity.Inode != uint64(stat.Ino) {
		t.Fatalf("replacement identity=%s error=%v, want device=%d inode=%d", loss.Identity, err, stat.Dev, stat.Ino)
	}
}

func lockTestReadRun(t *testing.T, conn *sqlite3.Conn) broker.RunRecord {
	t.Helper()
	run, err := broker.GetRun(conn, 21)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

func lockTestError(t *testing.T, err error, want string) {
	t.Helper()
	if want == "" && err == nil || want != "" && err != nil && strings.Contains(err.Error(), want) {
		return
	}
	t.Fatalf("error=%v, want %q", err, want)
}

func lockTestBytes(t *testing.T, path string, want []byte) {
	t.Helper()
	got, err := os.ReadFile(path)
	if err != nil || !bytes.Equal(got, want) {
		t.Fatalf("file %q changed: got %d bytes, want %d, error=%v", path, len(got), len(want), err)
	}
}

func lockTestClose(t *testing.T, closer io.Closer) {
	t.Helper()
	if err := closer.Close(); err != nil {
		t.Error(err)
	}
}

func lockTestWrite(t *testing.T, path string, body []byte) {
	t.Helper()
	if err := os.WriteFile(path, body, 0o600); err != nil {
		t.Fatal(err)
	}
}

func lockTestRename(t *testing.T, from, to string) {
	t.Helper()
	if err := os.Rename(from, to); err != nil {
		t.Fatal(err)
	}
}

func lockTestRemove(t *testing.T, path string) {
	t.Helper()
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
}

func lockTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func lockTestDeadline() time.Time { return time.Now().Add(5 * time.Second) }
