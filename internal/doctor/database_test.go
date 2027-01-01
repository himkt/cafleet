package doctor

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"testing"
	"time"

	"github.com/himkt/cafleet"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestReportClassifiesDatabaseWithoutMutation(t *testing.T) {
	home := doctorPrivateEnvironment(t)
	const missing = "no cafleet database; run 'cafleet setup'"
	for _, tc := range []struct {
		name   string
		setup  func(*testing.T, string)
		status string
		detail func(string) string
	}{
		{"missing", nil, "error", func(string) string { return missing }},
		{"empty", func(t *testing.T, path string) { doctorWriteDB(t, path, nil) }, "error", func(string) string { return missing }},
		{"current", doctorInitializeDB, "ok", func(path string) string { return "cafleet " + cafleet.Version + " at " + path }},
		{"prior release", func(t *testing.T, path string) {
			doctorSetPriorVersion(t, doctorInitializeConn(t, path))
		}, "error", doctorIncompatible},
		{"foreign SQLite", func(t *testing.T, path string) {
			doctorExecDB(t, doctorOpenDB(t, path), "CREATE TABLE foreign_fixture (id INTEGER)")
		}, "error", doctorIncompatible},
		{"invalid bytes", func(t *testing.T, path string) {
			doctorWriteDB(t, path, []byte("not a SQLite database"))
		}, "error", doctorIncompatible},
	} {
		t.Run(tc.name, func(t *testing.T) {
			path := filepath.Join(home, tc.name+".db")
			if tc.setup != nil {
				tc.setup(t, path)
			}
			doctorAssertDatabase(t, "sqlite:///"+path, path, tc.status, tc.detail(path))
		})
	}
}

func TestReportRejectsDatabaseURLWithNoSQLiteScheme(t *testing.T) {
	doctorPrivateEnvironment(t)
	const url = "postgres://private/db"
	doctorAssertDatabaseRow(t, url, "error", "database URL must use the sqlite scheme (sqlite:///<path>); got '"+url+"'")
}

func TestReportRefusesPriorReleaseMarkerInWALWithoutMutation(t *testing.T) {
	path := filepath.Join(doctorPrivateEnvironment(t), "wal.db")
	writer := doctorInitializeConn(t, path)
	doctorExecDB(t, writer, "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0")
	base, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	doctorSetPriorVersion(t, writer)
	files := doctorDBSnapshot(t, path)
	if files[""] != string(base) || len(files["-wal"]) == 0 || len(files["-shm"]) == 0 {
		t.Fatal("fixture must have an unchanged base and a committed prior marker in WAL")
	}
	doctorAssertDatabase(t, "sqlite:///"+path, path, "error", doctorIncompatible(path))
}

func doctorAssertDatabase(t *testing.T, url, path, status, detail string) {
	t.Helper()
	before := doctorDBSnapshot(t, path)
	doctorAssertDatabaseRow(t, url, status, detail)
	after := doctorDBSnapshot(t, path)
	if !reflect.DeepEqual(before, after) {
		t.Fatal("doctor changed database or SQLite sidecar existence or bytes")
	}
}

func doctorAssertDatabaseRow(t *testing.T, url, status, detail string) {
	t.Helper()
	line, err := Report(url, true, true)
	doctorAssertError(t, err, status == "error")
	var rows []Check
	if err := json.Unmarshal([]byte(line), &rows); err != nil {
		t.Fatalf("decode report: %v", err)
	}
	want := Check{Name: "database", Status: status, Detail: detail}
	if len(rows) < 3 || rows[2] != want {
		t.Fatalf("report %s, want third row %+v", line, want)
	}
}

func doctorDBSnapshot(t *testing.T, path string) map[string]string {
	t.Helper()
	files := make(map[string]string)
	for _, suffix := range []string{"", "-journal", "-wal", "-shm"} {
		body, err := os.ReadFile(path + suffix)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			t.Fatal(err)
		}
		files[suffix] = string(body)
	}
	return files
}

func doctorIncompatible(path string) string {
	return "database format is incompatible at '" + path + "'; choose an empty database path and run 'cafleet setup'."
}

func doctorInitializeDB(t *testing.T, path string) {
	t.Helper()
	doctorInitializeConn(t, path)
}

func doctorInitializeConn(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	return conn
}

func doctorOpenDB(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := sqlite3.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	return conn
}

func doctorSetPriorVersion(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	const prior = "0.0.1"
	if cafleet.Version == prior {
		t.Fatal("prior fixture release must differ from the candidate")
	}
	doctorExecDB(t, conn, "UPDATE cafleet_database SET cafleet_version="+sqlite3.Quote(prior))
}

func doctorExecDB(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func doctorWriteDB(t *testing.T, path string, body []byte) {
	t.Helper()
	if err := os.WriteFile(path, body, 0o600); err != nil {
		t.Fatal(err)
	}
}
