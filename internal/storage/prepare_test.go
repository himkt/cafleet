package storage

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

func TestPrepareAppliesMissingAndEmptyDatabases(t *testing.T) {
	for _, state := range []string{"missing parent", "empty file"} {
		t.Run(state, func(t *testing.T) {
			dir := t.TempDir()
			path := filepath.Join(dir, "nested", "state", "registry #?.db")
			if state == "empty file" {
				path = filepath.Join(dir, "empty.db")
				if err := os.WriteFile(path, nil, 0o600); err != nil {
					t.Fatal(err)
				}
			}
			if applied, err := Prepare(path); err != nil || !applied {
				t.Fatalf("Prepare %s = (%t, %v), want initialization", state, applied, err)
			}
			conn := openConn(t, path)
			checkValue(t, conn, "PRAGMA application_id", "1128351299")
			checkValue(t, conn, releaseQuery, cafleet.Version)
		})
	}
}

func TestPrepareCreatesParentAfterResolvingSymlinkBeforeDotDot(t *testing.T) {
	check := func(t *testing.T, initialize func(t *testing.T, scratch, path string)) {
		t.Helper()
		scratch := t.TempDir()
		target := filepath.Join(scratch, "actual", "child")
		if err := os.MkdirAll(target, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(target, filepath.Join(scratch, "link")); err != nil {
			t.Fatal(err)
		}
		initialize(t, scratch, scratch+"/link/../new-parent/database.db")
		wrong := filepath.Join(scratch, "new-parent")
		if _, err := os.Lstat(wrong); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("lexical parent %q: stat error %v; want absent", wrong, err)
		}
		path := filepath.Join(scratch, "actual", "new-parent", "database.db")
		info, err := os.Stat(path)
		if err != nil || !info.Mode().IsRegular() {
			t.Fatalf("resolved database %q: stat = %v, %v; want a regular file", path, info, err)
		}
		conn := openConn(t, path)
		checkValue(t, conn, releaseQuery, cafleet.Version)
	}
	t.Run("Go", func(t *testing.T) {
		check(t, func(t *testing.T, _, path string) {
			if applied, err := Prepare(path); err != nil || !applied {
				t.Fatalf("Prepare(%q) = (%t, %v); want initialization", path, applied, err)
			}
		})
	})
	t.Run("Rust reference", func(t *testing.T) {
		reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE")
		if !ok {
			t.Skip("mise //:go-parity supplies CAFLEET_RUST_REFERENCE")
		}
		if !filepath.IsAbs(reference) {
			t.Fatalf("CAFLEET_RUST_REFERENCE must be absolute: %q", reference)
		}
		check(t, func(t *testing.T, scratch, path string) {
			home := filepath.Join(scratch, "home")
			if err := os.Mkdir(home, 0o700); err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
			defer cancel()
			cmd := exec.CommandContext(ctx, reference, "setup", "--database-url", "sqlite:///"+path, "--coding-agent", "codex")
			cmd.Dir = scratch
			cmd.Env = []string{"HOME=" + home, "CODEX_HOME=" + filepath.Join(home, ".codex"), "TMPDIR=" + scratch}
			if output, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("Rust setup for %q: %v\n%s", path, err, output)
			}
		})
	})
}

func TestPrepareAcceptsCurrentDatabaseWithAnotherWriter(t *testing.T) {
	writer, path := initializedFile(t)
	instance := readValue(t, writer, instanceQuery)
	execSQL(t, writer, `INSERT INTO fleets(fleet_id, name, created_at) VALUES(1, 'retained', 'fixture');
BEGIN IMMEDIATE; UPDATE fleets SET name='uncommitted' WHERE fleet_id=1`)
	if applied, err := Prepare(path); err != nil || applied {
		t.Fatalf("Prepare current database = (%t, %v), want already current", applied, err)
	}
	execSQL(t, writer, "ROLLBACK")
	checkValue(t, writer, "SELECT name FROM fleets WHERE fleet_id=1", "retained")
	checkValue(t, writer, instanceQuery, instance)
}

func TestPreparePreservesRejectedDatabaseFiles(t *testing.T) {
	const downgrade = "UPDATE cafleet_database SET cafleet_version='" + incompatibleVersion + "'"
	for _, fixture := range []struct {
		name, change string
		wal          bool
	}{
		{name: "foreign application", change: "PRAGMA application_id=42"},
		{name: "previous release", change: downgrade},
		{name: "previous release only in WAL", change: downgrade, wal: true},
	} {
		t.Run(fixture.name, func(t *testing.T) {
			writer, path := initializedFile(t)
			var reader *sqlite3.Conn
			var currentMain []byte
			if fixture.wal {
				checkValue(t, writer, "PRAGMA journal_mode=WAL", "wal")
				execSQL(t, writer, "PRAGMA wal_autocheckpoint=0")
				checkValue(t, writer, "PRAGMA wal_checkpoint(TRUNCATE)", "0")
				reader = openConn(t, path)
				execSQL(t, reader, "BEGIN")
				checkValue(t, reader, releaseQuery, cafleet.Version)
				currentMain = databaseFiles(t, path)[""]
			}
			execSQL(t, writer, fixture.change)
			before := databaseFiles(t, path)
			if fixture.wal && (!bytes.Equal(before[""], currentMain) || len(before["-wal"]) == 0 || len(before["-shm"]) == 0) {
				t.Fatal("prior release fixture must change the release in WAL only and retain the SHM sidecar")
			}
			want := fmt.Sprintf("database format is incompatible at '%s'; choose an empty database path and run 'cafleet setup'.", path)
			if applied, err := Prepare(path); err == nil || applied || err.Error() != want {
				t.Fatalf("Prepare rejected database = (%t, %v), want %q", applied, err, want)
			}
			checkDatabaseFiles(t, path, before)
			if reader != nil {
				checkValue(t, reader, releaseQuery, cafleet.Version)
				execSQL(t, reader, "ROLLBACK")
			}
		})
	}
}

func TestPrepareReportsObstructedParentDirectory(t *testing.T) {
	blocker := filepath.Join(t.TempDir(), "existing-file")
	if err := os.WriteFile(blocker, []byte("unchanged"), 0o600); err != nil {
		t.Fatal(err)
	}
	parent := filepath.Join(blocker, "nested")
	want := fmt.Sprintf("cannot create %s: Not a directory (os error 20)", parent)
	if applied, err := Prepare(filepath.Join(parent, "registry.db")); err == nil || applied || err.Error() != want {
		t.Fatalf("Prepare obstructed path = (%t, %v), want %q", applied, err, want)
	}
	contents, err := os.ReadFile(blocker)
	if err != nil || string(contents) != "unchanged" {
		t.Fatalf("obstructing file = (%q, %v), want unchanged", contents, err)
	}
}

func TestPrepareRollsBackConflictingSchemaAndCanRetry(t *testing.T) {
	path := filepath.Join(t.TempDir(), "conflict.db")
	conn := openConn(t, path)
	execSQL(t, conn, "CREATE VIEW messages AS SELECT 1 AS existing")
	before := databaseFiles(t, path)
	const want = "database initialization failed: view messages already exists"
	if applied, err := Prepare(path); err == nil || applied || !strings.HasPrefix(err.Error(), want) {
		t.Fatalf("Prepare conflicting schema = (%t, %v), want prefix %q", applied, err, want)
	}
	checkDatabaseFiles(t, path, before)
	checkValue(t, conn, "PRAGMA application_id", "0")
	checkValue(t, conn, "SELECT existing FROM messages", "1")
	execSQL(t, conn, "DROP VIEW messages")
	if applied, err := Prepare(path); err != nil || !applied {
		t.Fatalf("Prepare after removing conflicting view = (%t, %v), want initialization", applied, err)
	}
	checkValue(t, conn, releaseQuery, cafleet.Version)
}

func TestPrepareReportsFinalLiveReadFailureAfterCommit(t *testing.T) {
	path := filepath.Join(t.TempDir(), "registry.db")
	want := errors.New("database error: live setup read failed")
	for _, state := range []string{"newly applied", "already current"} {
		t.Run(state, func(t *testing.T) {
			calls := 0
			_, err := prepareWith(path, func(live *sqlite3.Conn) error {
				calls++
				if !live.GetAutocommit() {
					t.Error("final live validation ran inside an uncommitted transaction")
				}
				reader := openConn(t, path)
				checkValue(t, reader, releaseQuery, cafleet.Version)
				checkValue(t, live, releaseQuery, cafleet.Version)
				return want
			})
			if calls != 1 || !errors.Is(err, want) {
				t.Fatalf("final validation: %d calls, error %v, want one call and %v", calls, err, want)
			}
		})
	}
	if applied, err := Prepare(path); applied || err != nil {
		t.Fatalf("Prepare after final live read failure = (%t, %v), want already current", applied, err)
	}
}
