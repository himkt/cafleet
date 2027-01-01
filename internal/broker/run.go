package broker

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"path/filepath"
	"slices"
	"strings"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type RunStatus string
type OwnerKind string
type CleanupState string

type RunRecord struct {
	RunID, MemberID, FleetID, DirectorMemberID      int64
	Backend, LaunchNonce, RuntimePath, ResolvedMode string
	DatabaseIdentity                                storage.Identity
	DatabaseIdentityJSON                            string
	RequestedMode, NativeVersion                    *string
	Status                                          RunStatus
	OwnerEpoch, OwnerPID                            int64
	OwnerKind                                       OwnerKind
	OwnerStartIdentity                              string
	CleanupState                                    CleanupState
	RuntimeDirIdentityJSON, RunLockIdentityJSON     json.RawMessage
	RunnerPID, ChildPID, ExitCode                   *int64
	RunnerStartIdentity, ChildStartIdentity         *string
	StartedAt, LastHealthAt, EndedAt                *string
	CleanupDiagnosticsJSON                          json.RawMessage
	RecoveryOriginStatus                            *RunStatus
}

type RuntimeSnapshot struct {
	Run                  RunRecord
	CurrentInteractionID *int64
	UnresolvedInputIDs   []int64
}

const runColumns = `run_id, member_id, fleet_id, director_member_id, backend, database_identity_json,
	launch_nonce, runtime_path, requested_mode, resolved_mode, status, native_version, owner_epoch,
	owner_kind, owner_pid, owner_start_identity, cleanup_state, runtime_dir_identity_json, run_lock_identity_json,
	runner_pid, runner_start_identity, child_pid, child_start_identity, started_at, last_health_at,
	ended_at, exit_code, cleanup_diagnostics_json, recovery_origin_status`

func GetRun(conn *sqlite3.Conn, runID int64) (_ RunRecord, err error) {
	stmt, _, err := conn.Prepare(`SELECT ` + runColumns + ` FROM member_runs WHERE run_id=?1`)
	if err != nil {
		return RunRecord{}, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := stmt.BindInt64(1, runID); err != nil {
		return RunRecord{}, databaseError(err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return RunRecord{}, databaseError(err)
		}
		return RunRecord{}, fmt.Errorf("Run %d not found", runID)
	}
	return readRunRecord(stmt)
}

func GetRuntimeSnapshot(conn *sqlite3.Conn, runID int64) (RuntimeSnapshot, error) {
	run, err := GetRun(conn, runID)
	if err != nil {
		return RuntimeSnapshot{}, err
	}
	interactions, err := readRunIDs(conn, `SELECT interaction_id FROM member_interactions
		WHERE run_id=?1 AND closed_at IS NULL`, runID)
	if err != nil {
		return RuntimeSnapshot{}, err
	}
	unresolved, err := readRunIDs(conn, `SELECT input_id FROM member_input_operations WHERE run_id=?1
		AND (state IN ('in_progress','accepted','uncertain') OR (state='ready' AND deferred_at IS NOT NULL))
		ORDER BY input_id`, runID)
	if err != nil {
		return RuntimeSnapshot{}, err
	}
	snapshot := RuntimeSnapshot{Run: run, UnresolvedInputIDs: unresolved}
	if len(interactions) != 0 {
		snapshot.CurrentInteractionID = &interactions[0]
	}
	return snapshot, nil
}

func MemberRuntime(conn *sqlite3.Conn, memberID int64) (*RuntimeSnapshot, error) {
	ids, err := readRunIDs(conn, `SELECT run_id FROM member_runs WHERE member_id=?1 ORDER BY run_id DESC LIMIT 1`, memberID)
	if err != nil || len(ids) == 0 {
		return nil, err
	}
	snapshot, err := GetRuntimeSnapshot(conn, ids[0])
	if err != nil {
		return nil, err
	}
	return &snapshot, nil
}

func LiveMemberRuns(conn *sqlite3.Conn) ([]RunRecord, error) {
	ids, err := readRunIDs(conn, `SELECT (SELECT MAX(r.run_id) FROM member_runs r WHERE r.member_id=m.member_id)
		FROM members m JOIN fleets f ON f.fleet_id=m.fleet_id
		WHERE m.status='active' AND f.director_member_id IS NOT m.member_id
		AND EXISTS(SELECT 1 FROM member_runs r WHERE r.member_id=m.member_id)
		ORDER BY m.member_id`)
	if err != nil {
		return nil, err
	}
	runs := make([]RunRecord, 0, len(ids))
	for _, id := range ids {
		run, err := GetRun(conn, id)
		if err != nil {
			return nil, err
		}
		switch run.Status {
		case "exited", "failed", "lost":
		default:
			runs = append(runs, run)
		}
	}
	return runs, nil
}

func readRunIDs(conn *sqlite3.Conn, query string, args ...int64) (_ []int64, err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return nil, databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	for i, id := range args {
		if err := stmt.BindInt64(i+1, id); err != nil {
			return nil, databaseError(err)
		}
	}
	ids := []int64{}
	for stmt.Step() {
		id, err := readInt64(stmt, 0)
		if err != nil {
			return nil, err
		}
		ids = append(ids, id)
	}
	if err := stmt.Err(); err != nil {
		return nil, databaseError(err)
	}
	return ids, nil
}

func readRunRecord(stmt *sqlite3.Stmt) (RunRecord, error) {
	c := eventColumns{stmt: stmt}
	run := RunRecord{
		RunID: c.integer(), MemberID: c.integer(), FleetID: c.integer(), DirectorMemberID: c.integer(),
		Backend: c.text(), DatabaseIdentityJSON: string(eventColumn(&c, readRunObject)),
		LaunchNonce: c.text(), RuntimePath: c.text(), RequestedMode: c.optionalText(), ResolvedMode: c.text(),
		Status: eventColumn(&c, readRunStatus), NativeVersion: c.optionalText(), OwnerEpoch: c.integer(),
		OwnerKind: eventColumn(&c, readRunOwnerKind), OwnerPID: c.integer(), OwnerStartIdentity: c.text(),
		CleanupState: eventColumn(&c, readRunCleanupState), RuntimeDirIdentityJSON: readOptionalRunJSON(&c, readRunObject),
		RunLockIdentityJSON: readOptionalRunJSON(&c, readRunObject), RunnerPID: c.optionalInteger(),
		RunnerStartIdentity: c.optionalText(), ChildPID: c.optionalInteger(), ChildStartIdentity: c.optionalText(),
		StartedAt: c.optionalText(), LastHealthAt: c.optionalText(), EndedAt: c.optionalText(), ExitCode: c.optionalInteger(),
		CleanupDiagnosticsJSON: readOptionalRunJSON(&c, readRunArray), RecoveryOriginStatus: eventOptionalColumn(&c, readRunStatus),
	}
	if c.err != nil {
		return RunRecord{}, c.err
	}
	identity, err := storage.DecodeIdentity(run.DatabaseIdentityJSON)
	if err != nil {
		return RunRecord{}, invalidRunIdentity(run.DatabaseIdentityJSON, err)
	}
	run.DatabaseIdentity = identity
	return run, nil
}

func readRunStatus(stmt *sqlite3.Stmt, index int) (RunStatus, error) {
	return readRunEnum[RunStatus](stmt, index, "member_runs.status",
		"starting", "prepared", "running", "degraded", "recovering", "exited", "failed", "lost")
}

func readRunOwnerKind(stmt *sqlite3.Stmt, index int) (OwnerKind, error) {
	return readRunEnum[OwnerKind](stmt, index, "member_runs.owner_kind", "creator", "runner", "reconciler")
}

func readRunCleanupState(stmt *sqlite3.Stmt, index int) (CleanupState, error) {
	return readRunEnum[CleanupState](stmt, index, "member_runs.cleanup_state", "complete", "incomplete")
}

func readRunEnum[T ~string](stmt *sqlite3.Stmt, index int, field string, allowed ...T) (T, error) {
	text, err := readText(stmt, index)
	if err != nil {
		return "", err
	}
	if !slices.Contains(allowed, T(text)) {
		return "", eventInvalid(field, text)
	}
	return T(text), nil
}

func readOptionalRunJSON(c *eventColumns, read func(*sqlite3.Stmt, int) (json.RawMessage, error)) json.RawMessage {
	value := eventOptionalColumn(c, read)
	if value == nil {
		return nil
	}
	return *value
}

func readRunObject(stmt *sqlite3.Stmt, index int) (json.RawMessage, error) {
	return readRunJSON(stmt, index, "{")
}

func readRunArray(stmt *sqlite3.Stmt, index int) (json.RawMessage, error) {
	return readRunJSON(stmt, index, "[")
}

func readRunJSON(stmt *sqlite3.Stmt, index int, opening string) (json.RawMessage, error) {
	text, err := readText(stmt, index)
	if err != nil {
		return nil, err
	}
	raw := json.RawMessage(text)
	if !strings.HasPrefix(strings.TrimLeft(text, " \t\r\n"), opening) || !json.Valid(raw) {
		return nil, eventInvalid(stmt.ColumnName(index), "invalid JSON shape")
	}
	return raw, nil
}

func invalidRunIdentity(raw string, cause error) error {
	const field = "database_identity_json"
	var fields map[string]json.RawMessage
	if err := json.Unmarshal([]byte(raw), &fields); err != nil || fields == nil {
		return eventInvalid(field, "object required")
	}
	var path, instance *string
	if err := json.Unmarshal(fields["canonical_path"], &path); err != nil || path == nil {
		return eventInvalid(field, "canonical_path required")
	}
	if !filepath.IsAbs(*path) || strings.ContainsRune(*path, 0) {
		return eventInvalid(field, "absolute canonical path required")
	}
	if err := json.Unmarshal(fields["instance_id"], &instance); err != nil || instance == nil {
		return eventInvalid(field, "instance_id required")
	}
	if _, err := hex.DecodeString(*instance); err != nil || len(*instance) != 32 {
		return eventInvalid(field, "invalid hexadecimal identity")
	}
	for _, name := range []string{"device", "inode"} {
		var value *uint64
		if err := json.Unmarshal(fields[name], &value); err != nil || value == nil {
			return eventInvalid(field, "filesystem identity required")
		}
	}
	return eventInvalid(field, cause.Error())
}
