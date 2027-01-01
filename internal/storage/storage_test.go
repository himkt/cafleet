package storage

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"testing"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

const releaseQuery = "SELECT cafleet_version FROM cafleet_database WHERE singleton_id=1"
const instanceQuery = "SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1"
const catalogQuery = `SELECT type || ':' || name || ':' || tbl_name || ':' || coalesce(sql, '')
FROM sqlite_schema ORDER BY type, name`
const incompatibleVersion = "0.0.0"

func TestInitializeMatchesSharedSchema(t *testing.T) {
	conn, path := initializedFile(t)
	expected, err := sqlite3.Open(":memory:")
	if err != nil {
		t.Fatal(err)
	}
	cleanupConn(t, expected)
	execSQL(t, expected, string(cafleet.SchemaSQL))
	if want, got := readColumn(t, expected, catalogQuery), readColumn(t, conn, catalogQuery); !reflect.DeepEqual(got, want) {
		t.Fatalf("schema catalog differs from shared SQL\n got %q\nwant %q", got, want)
	}
	for _, check := range []struct{ sql, want string }{
		{"PRAGMA application_id", "1128351299"},
		{"PRAGMA foreign_keys", "1"},
		{"PRAGMA busy_timeout", "5000"},
		{"PRAGMA journal_mode", "delete"},
		{releaseQuery, cafleet.Version},
	} {
		checkValue(t, conn, check.sql, check.want)
	}
	if err := CheckRelease(path); err != nil {
		t.Fatal(err)
	}
	identity := readValue(t, conn, instanceQuery)
	other, _ := initializedFile(t)
	if !regexp.MustCompile(`^[0-9a-f]{32}$`).MatchString(identity) || identity == readValue(t, other, instanceQuery) {
		t.Fatalf("invalid or repeated database identity %q", identity)
	}
	execSQL(t, conn, "INSERT INTO fleets(fleet_id, name, created_at) VALUES(1, 'preserved', 'fixture')")
	if _, err := Prepare(path); err != nil {
		t.Fatal(err)
	}
	checkValue(t, conn, instanceQuery, identity)
	checkValue(t, conn, "SELECT name FROM fleets WHERE fleet_id=1", "preserved")
	if err := conn.Exec("INSERT INTO members(fleet_id, name, status, registered_at) VALUES(9, 'orphan', 'active', 'fixture')"); err == nil {
		t.Fatal("orphaned member insert succeeded")
	}
}

func TestInitializeRollsBackSQLiteFaultsAndCanRetry(t *testing.T) {
	for _, fault := range []struct {
		name        string
		want        error
		arm, disarm func(*testing.T, *sqlite3.Conn)
	}{
		{
			name:   "database full rolls back the transaction inside SQLite",
			want:   sqlite3.FULL,
			arm:    func(t *testing.T, conn *sqlite3.Conn) { execSQL(t, conn, "PRAGMA max_page_count=1") },
			disarm: func(t *testing.T, conn *sqlite3.Conn) { execSQL(t, conn, "PRAGMA max_page_count=65536") },
		},
		{
			name:   "commit hook rejects schema commit",
			want:   sqlite3.CONSTRAINT,
			arm:    func(t *testing.T, conn *sqlite3.Conn) { conn.CommitHook(func() bool { return false }) },
			disarm: func(t *testing.T, conn *sqlite3.Conn) { conn.CommitHook(nil) },
		},
	} {
		t.Run(fault.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "fault.db")
			selected, err := selectForSetup(t.Context(), path)
			if err != nil {
				t.Fatal(err)
			}
			conn, err := selected.open(path, sqlite3.OPEN_READWRITE)
			if err != nil {
				t.Fatal(err)
			}
			cleanupConn(t, conn)
			execSQL(t, conn, "CREATE VIEW retained AS SELECT 1")
			before := readColumn(t, conn, catalogQuery)
			fault.arm(t, conn)
			if _, err := selected.initialize(conn, path); !errors.Is(err, fault.want) {
				t.Fatalf("initialization error = %v, want %v", err, fault.want)
			}
			if !conn.GetAutocommit() {
				t.Fatal("failed initialization left a transaction open")
			}
			checkValue(t, conn, "PRAGMA application_id", "0")
			if got := readColumn(t, conn, catalogQuery); !reflect.DeepEqual(got, before) {
				t.Fatalf("failed initialization left sqlite_schema %q, want %q", got, before)
			}
			fault.disarm(t, conn)
			if _, err := selected.initialize(conn, path); err != nil {
				t.Fatalf("initialization retry: %v", err)
			}
			checkValue(t, conn, releaseQuery, cafleet.Version)
		})
	}
}

func TestCheckReleaseRefusesWithoutCreatingOrMutatingFiles(t *testing.T) {
	for _, fixture := range []struct {
		name string
		seed string
	}{
		{"absent", ""},
		{"foreign application ID", "PRAGMA application_id=42"},
		{"missing marker", "DELETE FROM cafleet_database"},
		{"prior release", "UPDATE cafleet_database SET cafleet_version='" + incompatibleVersion + "'"},
		{"BLOB marker containing current text", fmt.Sprintf("UPDATE cafleet_database SET cafleet_version=X'%x'", cafleet.Version)},
	} {
		t.Run(fixture.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "storage %23 #?.db")
			if fixture.seed != "" {
				conn := openConn(t, path)
				if _, err := Prepare(path); err != nil {
					t.Fatal(err)
				}
				execSQL(t, conn, fixture.seed)
			}
			before := databaseFiles(t, path)
			if err := CheckRelease(path); err == nil {
				t.Fatal("incompatible database passed preflight")
			}
			checkDatabaseFiles(t, path, before)
		})
	}
}

func initializedFile(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "fixture.db")
	conn := openConn(t, path)
	if _, err := Prepare(path); err != nil {
		t.Fatal(err)
	}
	return conn, path
}

func openConn(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := openConfigured(path, sqlite3.OPEN_READWRITE|sqlite3.OPEN_CREATE)
	if err != nil {
		t.Fatal(err)
	}
	cleanupConn(t, conn)
	return conn
}

func cleanupConn(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
}

func execSQL(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatalf("%s: %v", sql, err)
	}
}

func readColumn(t *testing.T, conn *sqlite3.Conn, sql string) []string {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatalf("%s: %v", sql, err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	var rows []string
	for stmt.Step() {
		rows = append(rows, stmt.ColumnText(0))
	}
	if err := stmt.Err(); err != nil {
		t.Fatalf("%s: %v", sql, err)
	}
	return rows
}

func readValue(t *testing.T, conn *sqlite3.Conn, sql string) string {
	t.Helper()
	rows := readColumn(t, conn, sql)
	if len(rows) != 1 {
		t.Fatalf("%s returned %d rows, want one", sql, len(rows))
	}
	return rows[0]
}

func checkValue(t *testing.T, conn *sqlite3.Conn, sql, want string) {
	t.Helper()
	if got := readValue(t, conn, sql); got != want {
		t.Fatalf("%s returned %q, want %q", sql, got, want)
	}
}

func databaseFiles(t *testing.T, path string) map[string][]byte {
	t.Helper()
	files := make(map[string][]byte)
	for _, suffix := range []string{"", "-wal", "-shm", "-journal"} {
		bytes, err := os.ReadFile(path + suffix)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			t.Fatal(err)
		}
		files[suffix] = bytes
	}
	return files
}

func checkDatabaseFiles(t *testing.T, path string, before map[string][]byte) {
	t.Helper()
	if !reflect.DeepEqual(databaseFiles(t, path), before) {
		t.Fatalf("database or sidecar bytes/existence changed at %s", path)
	}
}

func CheckRelease(path string) error {
	ctx, cancel := context.WithTimeout(context.Background(), busyTimeout)
	defer cancel()
	selected, err := inspectDatabase(ctx, path)
	if err == nil {
		err = selected.state.requireCurrent()
	}
	if err != nil {
		return fmt.Errorf("check database release at %q: %w", path, err)
	}
	return nil
}
