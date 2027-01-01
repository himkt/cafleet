package broker

import (
	"errors"
	"fmt"
	"unicode/utf8"

	"github.com/ncruces/go-sqlite3"
)

type RunnerDiagnosticSource string

type RunnerDiagnosticEntry struct {
	Source                   RunnerDiagnosticSource
	Message, FirstAt, LastAt string
	Count                    int64
}

const runnerDiagnosticRows = 256
const latestRunnerDiagnosticRows = 5

func PersistRunnerDiagnostics(conn *sqlite3.Conn, owner RunOwner, entries []RunnerDiagnosticEntry, dropped uint64, at string) error {
	return ownedTransaction(conn, owner, func(run RunRecord) error {
		return PersistRunnerDiagnosticsInTransaction(conn, run, entries, dropped, at)
	})
}

// PersistRunnerDiagnosticsInTransaction writes diagnostics for a run validated in the caller's transaction.
func PersistRunnerDiagnosticsInTransaction(conn *sqlite3.Conn, run RunRecord, entries []RunnerDiagnosticEntry, dropped uint64, at string) error {
	if conn.GetAutocommit() {
		return errors.New("runner diagnostics require a caller-owned transaction")
	}
	for _, entry := range entries {
		if err := upsertRunnerDiagnostic(conn, run.RunID, entry); err != nil {
			return err
		}
	}
	if dropped > 0 {
		overflow := RunnerDiagnosticEntry{
			Source: "event_writer", Message: fmt.Sprintf("diagnostic buffer overflow: %d entries dropped", dropped),
			FirstAt: at, LastAt: at, Count: 1,
		}
		if err := upsertRunnerDiagnostic(conn, run.RunID, overflow); err != nil {
			return err
		}
	}
	return execStatement(conn, `DELETE FROM member_runner_diagnostics WHERE run_id=?1 AND diagnostic_id NOT IN (
		SELECT diagnostic_id FROM member_runner_diagnostics WHERE run_id=?1
		ORDER BY last_at DESC, diagnostic_id DESC LIMIT ?2)`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, run.RunID), stmt.BindInt64(2, runnerDiagnosticRows))
	})
}

func upsertRunnerDiagnostic(conn *sqlite3.Conn, runID int64, entry RunnerDiagnosticEntry) error {
	if !utf8.ValidString(entry.Message) || !utf8.ValidString(entry.FirstAt) || !utf8.ValidString(entry.LastAt) {
		return errors.New("runner diagnostic requires UTF-8 text")
	}
	return execStatement(conn, `INSERT INTO member_runner_diagnostics(run_id,source,message,first_at,last_at,count)
		VALUES(?1,?2,?3,?4,?5,?6)
		ON CONFLICT(run_id,source,message) DO UPDATE SET last_at=excluded.last_at,
		count=CASE WHEN typeof(member_runner_diagnostics.count+excluded.count)='integer'
			THEN member_runner_diagnostics.count+excluded.count END`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindInt64(1, runID), stmt.BindText(2, string(entry.Source)),
			stmt.BindText(3, entry.Message), stmt.BindText(4, entry.FirstAt),
			stmt.BindText(5, entry.LastAt), stmt.BindInt64(6, entry.Count))
	})
}

func LatestRunnerDiagnostics(conn *sqlite3.Conn, runID int64) (_ []RunnerDiagnosticEntry, err error) {
	stmt, _, err := conn.Prepare(`SELECT MIN(diagnostic_id) OVER (),source,message,first_at,last_at,count
		FROM member_runner_diagnostics WHERE run_id=?1 ORDER BY last_at DESC, diagnostic_id DESC LIMIT ?2`)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := errors.Join(stmt.BindInt64(1, runID), stmt.BindInt64(2, latestRunnerDiagnosticRows)); err != nil {
		return nil, databaseError(err)
	}
	var entries []RunnerDiagnosticEntry
	for stmt.Step() {
		minID, err := readInt64(stmt, 0)
		if err != nil {
			return nil, err
		}
		if minID <= 0 {
			return nil, eventInvalid("member_runner_diagnostics.diagnostic_id", "expected a positive integer")
		}
		c := eventColumns{stmt: stmt, index: 1}
		source := eventColumn(&c, readRunnerDiagnosticSource)
		entry := RunnerDiagnosticEntry{
			Source: source, Message: c.text(), FirstAt: c.text(), LastAt: c.text(), Count: c.integer(),
		}
		if c.err != nil {
			return nil, c.err
		}
		entries = append(entries, entry)
	}
	if err := stmt.Err(); err != nil {
		return nil, databaseError(err)
	}
	return entries, nil
}

func readRunnerDiagnosticSource(stmt *sqlite3.Stmt, index int) (RunnerDiagnosticSource, error) {
	return readRunEnum[RunnerDiagnosticSource](stmt, index, "member_runner_diagnostics.source",
		"event_writer", "observation", "deferred_input", "queue_housekeeping",
		"preview_sweep", "input_result", "permission_answer", "shutdown")
}
