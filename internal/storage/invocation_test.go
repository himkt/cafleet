package storage

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

func assertInvocationError(t *testing.T, path string, deadline time.Time, want string) {
	t.Helper()
	conn, err := Invocation(path, deadline)
	if conn != nil {
		cleanupConn(t, conn)
		t.Fatalf("Invocation(%q) returned a connection and error %v; want no connection and %q", path, err, want)
	}
	if err == nil || err.Error() != want {
		t.Fatalf("Invocation(%q) error = %v; want %q", path, err, want)
	}
}

func TestInvocationRequiresSetupWithoutCreatingOrInitializing(t *testing.T) {
	for _, tc := range []struct {
		name  string
		empty bool
	}{
		{"absent parent", false},
		{"zero-byte database", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			root := t.TempDir()
			path := filepath.Join(root, "database.db")
			if tc.empty {
				if err := os.WriteFile(path, nil, 0o600); err != nil {
					t.Fatal(err)
				}
			} else {
				path = filepath.Join(root, "missing-parent", "database.db")
			}
			before := databaseFiles(t, path)
			assertInvocationError(t, path, time.Now().Add(5*time.Second), "no cafleet database; run 'cafleet setup'")
			checkDatabaseFiles(t, path, before)
			if !tc.empty {
				if _, err := os.Stat(filepath.Dir(path)); !errors.Is(err, os.ErrNotExist) {
					t.Fatalf("missing database parent stat = %v; want no directory", err)
				}
			}
		})
	}
}

func invocationWALWithoutSHM(t *testing.T, mainVersion, walVersion string) string {
	t.Helper()
	writer, source := initializedFile(t)
	execSQL(t, writer, "UPDATE cafleet_database SET cafleet_version="+sqlite3.Quote(mainVersion))
	checkValue(t, writer, releaseQuery, mainVersion)
	checkValue(t, writer, "PRAGMA journal_mode=WAL", "wal")
	execSQL(t, writer, "PRAGMA wal_autocheckpoint=0; UPDATE cafleet_database SET cafleet_version="+sqlite3.Quote(walVersion))
	checkValue(t, writer, releaseQuery, walVersion)

	path := filepath.Join(t.TempDir(), "selected %23 #?.db")
	files := databaseFiles(t, source)
	for _, suffix := range []string{"", "-wal"} {
		contents := files[suffix]
		if len(contents) == 0 {
			t.Fatalf("fixture did not produce %q bytes", suffix)
		}
		if err := os.WriteFile(path+suffix, contents, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return path
}

func TestInvocationRejectsIncompatibleCommittedWALBeforeWritableOpen(t *testing.T) {
	path := invocationWALWithoutSHM(t, cafleet.Version, incompatibleVersion)
	before := databaseFiles(t, path)
	want := fmt.Sprintf("database format is incompatible at '%s'; choose an empty database path and run 'cafleet setup'.", path)
	assertInvocationError(t, path, time.Now().Add(5*time.Second), want)
	checkDatabaseFiles(t, path, before)
}

func TestInvocationReturnsWritableCurrentConnectionWithStandardDefaults(t *testing.T) {
	path := invocationWALWithoutSHM(t, incompatibleVersion, cafleet.Version)
	conn, err := Invocation(path, time.Now().Add(5*time.Second))
	if err != nil || conn == nil {
		t.Fatalf("Invocation returned %v, %v; want a writable connection", conn, err)
	}
	cleanupConn(t, conn)
	if !conn.GetAutocommit() || conn.GetInterrupt().Done() != nil {
		t.Fatal("invocation retained a transaction or the admission interrupt context")
	}
	checkValue(t, conn, "PRAGMA foreign_keys", "1")
	checkValue(t, conn, "PRAGMA busy_timeout", "5000")
	checkValue(t, conn, releaseQuery, cafleet.Version)
	execSQL(t, conn, "INSERT INTO fleets(name, created_at) VALUES('invocation fixture', 'fixture')")
	reader := openConn(t, path)
	checkValue(t, reader, "SELECT name FROM fleets", "invocation fixture")
}

func TestReadOnlyReturnsCurrentConnectionAndRefusesWrites(t *testing.T) {
	writer, path := initializedFile(t)
	execSQL(t, writer, "INSERT INTO fleets(name, created_at) VALUES('inspection fixture', 'fixture')")
	before := databaseFiles(t, path)

	conn, err := ReadOnly(path, time.Now().Add(5*time.Second))
	if err != nil || conn == nil {
		t.Fatalf("ReadOnly returned %v, %v; want a current database connection", conn, err)
	}
	cleanupConn(t, conn)
	if !conn.GetAutocommit() || conn.GetInterrupt().Done() != nil {
		t.Fatal("read-only connection retained a transaction or the admission interrupt context")
	}
	checkValue(t, conn, "PRAGMA foreign_keys", "1")
	checkValue(t, conn, "PRAGMA busy_timeout", "5000")
	checkValue(t, conn, releaseQuery, cafleet.Version)
	checkValue(t, conn, "SELECT name FROM fleets", "inspection fixture")
	if err := conn.Exec("INSERT INTO fleets(name, created_at) VALUES('unexpected write', 'fixture')"); !errors.Is(err, sqlite3.READONLY) {
		t.Fatalf("read-only connection write = %v; want SQLITE_READONLY", err)
	}
	if err := conn.Close(); err != nil {
		t.Fatal(err)
	}
	checkDatabaseFiles(t, path, before)
}

func TestInvocationHonorsDeadlineDuringWALPreflight(t *testing.T) {
	writer, path := initializedFile(t)
	checkValue(t, writer, "PRAGMA locking_mode=EXCLUSIVE", "exclusive")
	checkValue(t, writer, "PRAGMA journal_mode=WAL", "wal")
	execSQL(t, writer, "BEGIN EXCLUSIVE")
	defer func() {
		if !writer.GetAutocommit() {
			execSQL(t, writer, "ROLLBACK")
		}
	}()
	probe, err := sqlite3.OpenFlags(path, sqlite3.OPEN_READONLY)
	if err != nil {
		t.Fatal(err)
	}
	cleanupConn(t, probe)
	if err := probe.Exec("PRAGMA schema_version"); !errors.Is(err, sqlite3.BUSY) {
		t.Fatalf("fixture schema read = %v; want an exclusive SQLite lock", err)
	}
	if err := probe.Close(); err != nil {
		t.Fatal(err)
	}

	before := databaseFiles(t, path)
	const budget = 150 * time.Millisecond
	start := time.Now()
	assertInvocationError(t, path, start.Add(budget), "operation exceeded its deadline")
	if elapsed := time.Since(start); elapsed < budget || elapsed > 2*time.Second {
		t.Fatalf("blocked invocation took %s with a %s inherited budget", elapsed, budget)
	}
	checkDatabaseFiles(t, path, before)
}
