package storage

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

const longStatement = `WITH RECURSIVE numbers(n) AS (
    VALUES(0) UNION ALL SELECT n+1 FROM numbers WHERE n<1000000000
) SELECT sum(n) FROM numbers`

func TestWithBudgetCancelsStatementsAtEarlierNestedDeadline(t *testing.T) {
	conn := openConn(t, ":memory:")
	original, cancel := context.WithTimeout(context.Background(), 4*time.Second)
	defer cancel()
	conn.SetInterrupt(original)
	start := time.Now()
	called := false
	err := WithBudget(conn, start.Add(150*time.Millisecond), func() error {
		return WithBudget(conn, start.Add(5*time.Second), func() error {
			called = true
			return conn.Exec(longStatement)
		})
	})
	if !called || err == nil {
		t.Fatalf("long statement admission = %t, error = %v", called, err)
	}
	if elapsed := time.Since(start); elapsed < 120*time.Millisecond || elapsed > 3*time.Second {
		t.Fatalf("long statement ended after %s, want the earlier deadline", elapsed)
	}
	if conn.GetInterrupt() != original {
		t.Fatal("original interrupt context was not restored")
	}
	checkValue(t, conn, "SELECT 42", "42")
	cancel()
	if err := conn.Exec("SELECT 42"); !errors.Is(err, sqlite3.INTERRUPT) {
		t.Fatalf("original context no longer interrupts SQL: %v", err)
	}
}

func TestWithBudgetRejectsExpiredAdmissionAndRestoresOnReturn(t *testing.T) {
	conn := openConn(t, ":memory:")
	original, cancel := context.WithCancel(context.Background())
	defer cancel()
	conn.SetInterrupt(original)
	execSQL(t, conn, "PRAGMA busy_timeout=137")
	want := errors.New("permanent work failure")
	if err := WithBudget(conn, time.Now().Add(-time.Second), func() error {
		t.Error("expired budget ran work")
		return nil
	}); err == nil {
		t.Fatal("expired admission succeeded")
	}
	for _, result := range []error{nil, want} {
		if err := WithBudget(conn, time.Now().Add(5*time.Second), func() error { return result }); !errors.Is(err, result) {
			t.Fatalf("work result = %v, want %v", err, result)
		}
		if conn.GetInterrupt() != original {
			t.Fatal("original interrupt context was not restored")
		}
		checkValue(t, conn, "PRAGMA busy_timeout", "137")
	}
	func() {
		defer func() {
			if got := recover(); got != want {
				t.Errorf("panic value = %v, want %v", got, want)
			}
		}()
		_ = WithBudget(conn, time.Now().Add(5*time.Second), func() error { panic(want) })
	}()
	if conn.GetInterrupt() != original {
		t.Fatal("panic left the temporary interrupt context installed")
	}
	checkValue(t, conn, "PRAGMA busy_timeout", "137")
}

func TestWithBudgetAllowsRecoveryAfterInterruptedRollback(t *testing.T) {
	conn := openConn(t, ":memory:")
	execSQL(t, conn, "CREATE TABLE effects(value TEXT); BEGIN; INSERT INTO effects VALUES('discarded')")
	deadline := time.Now().Add(60 * time.Millisecond)
	var rollbackError error
	err := WithBudget(conn, deadline, func() error {
		select {
		case <-conn.GetInterrupt().Done():
			rollbackError = conn.Exec("ROLLBACK")
			return rollbackError
		case <-time.After(3 * time.Second):
			return errors.New("scope never interrupted the connection")
		}
	})
	if err == nil || !errors.Is(rollbackError, sqlite3.INTERRUPT) || conn.GetAutocommit() {
		t.Fatalf("rollback error = %v, scope error = %v, autocommit = %t", rollbackError, err, conn.GetAutocommit())
	}
	execSQL(t, conn, "ROLLBACK; BEGIN; INSERT INTO effects VALUES('retried'); COMMIT")
	checkValue(t, conn, "SELECT value FROM effects", "retried")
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
