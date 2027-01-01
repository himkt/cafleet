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

func TestWithBudgetBoundsBlockedCommitAndAllowsRollbackAndRetry(t *testing.T) {
	writer, path := initializedFile(t)
	execSQL(t, writer, "CREATE TABLE effects(value TEXT)")
	reader := openConn(t, path)
	execSQL(t, reader, "BEGIN")
	checkValue(t, reader, "SELECT count(*) FROM effects", "0")
	execSQL(t, writer, "PRAGMA busy_timeout=1500; BEGIN IMMEDIATE; INSERT INTO effects VALUES('aborted')")

	start := time.Now()
	err := WithBudget(writer, start.Add(150*time.Millisecond), func() error { return writer.Exec("COMMIT") })
	if err == nil {
		t.Fatal("commit succeeded while the rollback-journal reader held a lock")
	}
	if elapsed := time.Since(start); elapsed < 120*time.Millisecond || elapsed > 1200*time.Millisecond {
		t.Fatalf("blocked commit ended after %s, want the scoped busy deadline", elapsed)
	}
	checkValue(t, writer, "PRAGMA busy_timeout", "1500")
	if writer.GetAutocommit() {
		t.Fatal("busy COMMIT unexpectedly ended the transaction before caller recovery")
	}
	execSQL(t, writer, "ROLLBACK")
	execSQL(t, reader, "COMMIT")
	checkValue(t, reader, "SELECT count(*) FROM effects", "0")
	if err := WithBudget(writer, time.Now().Add(3*time.Second), func() error {
		return writer.Exec("BEGIN IMMEDIATE; INSERT INTO effects VALUES('committed'); COMMIT")
	}); err != nil {
		t.Fatalf("retry after busy commit: %v", err)
	}
	checkValue(t, reader, "SELECT value FROM effects", "committed")
}

func TestWithBudgetRestoresCustomBusyHandlerAfterBlockedWrite(t *testing.T) {
	writer, path := initializedFile(t)
	execSQL(t, writer, "BEGIN IMMEDIATE")
	defer execSQL(t, writer, "ROLLBACK")
	blocked := openConn(t, path)
	original, cancel := context.WithTimeout(context.Background(), 4*time.Second)
	defer cancel()
	blocked.SetInterrupt(original)
	var busyContext context.Context
	retry := true
	if err := blocked.BusyHandler(func(ctx context.Context, _ int) bool {
		busyContext = ctx
		if retry {
			time.Sleep(time.Millisecond)
		}
		return retry
	}); err != nil {
		t.Fatal(err)
	}
	start := time.Now()
	err := WithBudget(blocked, start.Add(150*time.Millisecond), func() error {
		return blocked.Exec("INSERT INTO fleets(name, created_at) VALUES('blocked', 'fixture')")
	})
	if err == nil {
		t.Fatal("write under live lock succeeded")
	}
	if elapsed := time.Since(start); elapsed < 120*time.Millisecond || elapsed > 3*time.Second {
		t.Fatalf("blocked write ended after %s, want the scoped deadline", elapsed)
	}
	retry = false
	busyContext = nil
	if err := blocked.Exec("BEGIN IMMEDIATE"); !errors.Is(err, sqlite3.BUSY) {
		t.Fatalf("second write-lock error = %v, want SQLITE_BUSY", err)
	}
	if busyContext != original {
		t.Fatal("contention did not invoke the original busy handler with its restored context")
	}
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
