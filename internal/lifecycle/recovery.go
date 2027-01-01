//go:build darwin || linux

package lifecycle

import (
	"bytes"
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type ProcessEvidence uint8

const (
	ProcessUnknown ProcessEvidence = iota
	ProcessAlive
	ProcessTerminated
)

type RecoveryHealth struct {
	Matching bool
	Reason   string
}

type RecoveryHost interface {
	Now() time.Time
	WallStamp() string
	CurrentProcess() (host.ProcessIdentity, error)
	ProcessEvidence(process host.ProcessIdentity, deadline time.Time) (ProcessEvidence, error)
	Health(run broker.RunRecord, deadline time.Time) (RecoveryHealth, error)
	CleanupOwned(run broker.RunRecord, deadlines ShutdownDeadlines) (ShutdownOutcome, error)
	UnlinkDescriptor(path string, deadline time.Time) error
}

type RecoveryOutcome string

const (
	Recovered         RecoveryOutcome = "recovered"
	Recovering        RecoveryOutcome = "recovering"
	LiveOrUnreachable RecoveryOutcome = "live_or_unreachable"
)

var errRecoveryDeadline = errors.New("operation exceeded its deadline")

type RecoveryReport struct {
	MemberID, RunID    int64
	Outcome            RecoveryOutcome
	Status             broker.RunStatus
	CleanupDiagnostics []json.RawMessage
}

type RecoveryCompletion struct {
	Report RecoveryReport
	Run    broker.RunRecord
}

func ValidateRecoveryCompletion(expected broker.RunRecord, result RecoveryCompletion) error {
	run := result.Run
	report := result.Report
	proven := expected
	proven.OwnerEpoch, proven.OwnerKind = run.OwnerEpoch, run.OwnerKind
	proven.OwnerPID, proven.OwnerStartIdentity = run.OwnerPID, run.OwnerStartIdentity
	if !stableRunIdentityEqual(proven, run) || report.MemberID != expected.MemberID ||
		report.RunID != expected.RunID || report.Status != run.Status ||
		(!sameRecoveryOwner(expected, run) &&
			(expected.OwnerEpoch == math.MaxInt64 || run.OwnerEpoch != expected.OwnerEpoch+1 || run.OwnerKind != "reconciler" ||
				run.OwnerPID <= 0 || strings.TrimSpace(run.OwnerStartIdentity) == "")) {
		return errors.New("recovery completion does not match the pinned deletion target")
	}
	return nil
}

// SameStableRunIdentity compares a runner binding across changes to its status and diagnostics.
func SameStableRunIdentity(a, b broker.RunRecord) bool {
	return a.RunID == b.RunID && a.MemberID == b.MemberID && a.FleetID == b.FleetID &&
		a.DirectorMemberID == b.DirectorMemberID && a.Backend == b.Backend && a.LaunchNonce == b.LaunchNonce &&
		a.RuntimePath == b.RuntimePath && sameRecoveryOwner(a, b) &&
		a.DatabaseIdentity.Same(b.DatabaseIdentity) && sameRecoveryJSON(a.DatabaseIdentityJSON, b.DatabaseIdentityJSON) &&
		sameRecoveryJSON(string(a.RuntimeDirIdentityJSON), string(b.RuntimeDirIdentityJSON)) &&
		sameRecoveryJSON(string(a.RunLockIdentityJSON), string(b.RunLockIdentityJSON)) &&
		sameRecoveryValue(a.RunnerPID, b.RunnerPID) && sameRecoveryValue(a.RunnerStartIdentity, b.RunnerStartIdentity) &&
		sameRecoveryValue(a.ChildPID, b.ChildPID) && sameRecoveryValue(a.ChildStartIdentity, b.ChildStartIdentity)
}

func stableRunIdentityEqual(a, b broker.RunRecord) bool {
	return SameStableRunIdentity(a, b)
}

func sameRecoveryOwner(a, b broker.RunRecord) bool {
	return a.OwnerEpoch == b.OwnerEpoch && a.OwnerKind == b.OwnerKind &&
		a.OwnerPID == b.OwnerPID && a.OwnerStartIdentity == b.OwnerStartIdentity
}

func sameRecoveryJSON(a, b string) bool {
	if a == b {
		return true
	}
	left, right := jsontext.Value(a), jsontext.Value(b)
	return left.Format(jsontext.ReorderRawObjects(true)) == nil &&
		right.Format(jsontext.ReorderRawObjects(true)) == nil && bytes.Equal(left, right)
}

func sameRecoveryValue[T comparable](a, b *T) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}

func recoveryDiagnostics(run broker.RunRecord) ([]json.RawMessage, error) {
	items := []json.RawMessage{}
	if len(run.CleanupDiagnosticsJSON) != 0 {
		if err := json.Unmarshal(run.CleanupDiagnosticsJSON, &items); err != nil || items == nil {
			return nil, errors.New("runtime cleanup diagnostics must be an array")
		}
	}
	return items, nil
}

func recoveryCompletion(run broker.RunRecord, outcome RecoveryOutcome) (RecoveryCompletion, error) {
	diagnostics, err := recoveryDiagnostics(run)
	if err != nil {
		return RecoveryCompletion{}, err
	}
	return RecoveryCompletion{Run: run, Report: RecoveryReport{
		MemberID: run.MemberID, RunID: run.RunID, Outcome: outcome, Status: run.Status, CleanupDiagnostics: diagnostics,
	}}, nil
}

func recoveryRunSettled(run broker.RunRecord) bool {
	return run.CleanupState == "complete" &&
		(run.Status == "exited" || run.Status == "failed" || run.Status == "lost")
}

func readRecoverySnapshot(conn *sqlite3.Conn, expected broker.RunRecord) (broker.RunRecord, *broker.Placement, error) {
	if expected.MemberID <= 0 {
		return broker.RunRecord{}, nil, errors.New("positive recovery member ID required")
	}
	current, err := broker.MemberRuntime(conn, expected.MemberID)
	if err != nil {
		return broker.RunRecord{}, nil, err
	}
	if current == nil {
		return broker.RunRecord{}, nil, errors.New("recorded runtime disappeared during recovery")
	}
	database, err := storage.ReadIdentity(conn)
	if err != nil {
		return broker.RunRecord{}, nil, err
	}
	if !database.Same(expected.DatabaseIdentity) {
		return broker.RunRecord{}, nil, errors.New("runtime database identity changed")
	}
	placement, err := readRecoveryPlacement(conn, expected.MemberID)
	if err != nil {
		return broker.RunRecord{}, nil, err
	}
	return current.Run, placement, nil
}

func readRecoveryPlacement(conn *sqlite3.Conn, memberID int64) (_ *broker.Placement, err error) {
	stmt, _, err := conn.Prepare(`SELECT ` + broker.PlacementColumns + `
		FROM member_placements p JOIN members m USING (member_id) WHERE p.member_id=?1`)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, memberID); err != nil {
		return nil, err
	}
	if !stmt.Step() {
		return nil, stmt.Err()
	}
	placement, err := broker.ReadPlacement(stmt, 0)
	if err != nil {
		return nil, err
	}
	return &placement, nil
}

func sameRecoveryPlacement(a, b *broker.Placement) bool {
	if a == nil || b == nil {
		return a == b
	}
	return a.Backend == b.Backend && a.MuxSession == b.MuxSession && a.CodingAgent == b.CodingAgent &&
		a.CreatedAt == b.CreatedAt && a.MuxServer == b.MuxServer && a.WindowOrdinal == b.WindowOrdinal &&
		a.ColumnSide == b.ColumnSide && sameRecoveryValue(a.MuxWindowID, b.MuxWindowID) &&
		sameRecoveryValue(a.MuxWindowName, b.MuxWindowName) && sameRecoveryValue(a.MuxPaneID, b.MuxPaneID)
}

func checkRecoverySnapshot(conn *sqlite3.Conn, expected broker.RunRecord, placement *broker.Placement) (broker.RunRecord, error) {
	current, recordedPlacement, err := readRecoverySnapshot(conn, expected)
	if err != nil {
		return broker.RunRecord{}, err
	}
	if !stableRunIdentityEqual(current, expected) || !sameRecoveryPlacement(recordedPlacement, placement) {
		return broker.RunRecord{}, errors.New("runtime ownership or placement changed during recovery")
	}
	return current, nil
}

func advanceRecoveryOwner(conn *sqlite3.Conn, expected broker.RunRecord, process host.ProcessIdentity) (broker.RunRecord, error) {
	if conn.GetAutocommit() {
		return broker.RunRecord{}, errors.New("recovery takeover requires a caller-owned transaction")
	}
	current, err := broker.ValidateOwner(conn, expected.Owner())
	if err != nil {
		return broker.RunRecord{}, err
	}
	if !stableRunIdentityEqual(current, expected) {
		return broker.RunRecord{}, errors.New("recovery ownership changed before CAS")
	}
	if current.OwnerEpoch == math.MaxInt64 {
		return broker.RunRecord{}, errors.New("owner epoch exhausted")
	}
	if process.PID <= 0 || process.PID > math.MaxInt32 || strings.TrimSpace(process.StartIdentity) == "" {
		return broker.RunRecord{}, errors.New("invalid reconciler process generation")
	}
	if err := updateRecoveryOwner(conn, current, process); err != nil {
		return broker.RunRecord{}, err
	}
	retired, err := broker.RetirePreview(conn, current.MemberID, nil)
	if err != nil {
		return broker.RunRecord{}, err
	}
	if retired != nil {
		if err := noteRecoveryTakeover(conn, current, *retired); err != nil {
			return broker.RunRecord{}, err
		}
	}
	return broker.GetRun(conn, expected.RunID)
}

func updateRecoveryOwner(conn *sqlite3.Conn, current broker.RunRecord, process host.ProcessIdentity) (err error) {
	stmt, _, err := conn.Prepare(`UPDATE member_runs SET owner_epoch=?1,owner_kind='reconciler',owner_pid=?2,
		owner_start_identity=?3,recovery_origin_status=COALESCE(recovery_origin_status,status),status='recovering'
		WHERE run_id=?4 AND owner_epoch=?5`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindInt64(1, current.OwnerEpoch+1), stmt.BindInt64(2, int64(process.PID)),
		stmt.BindText(3, process.StartIdentity), stmt.BindInt64(4, current.RunID), stmt.BindInt64(5, current.OwnerEpoch)); err != nil {
		return err
	}
	if err := stmt.Exec(); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return errors.New("recovery takeover lost CAS")
	}
	return nil
}

func noteRecoveryTakeover(conn *sqlite3.Conn, run broker.RunRecord, messageID int64) (err error) {
	entries, err := recoveryDiagnostics(run)
	if err != nil {
		return err
	}
	diagnostic, err := jsonv2.Marshal(fmt.Sprintf("message %d: preview delivery uncertain after recovery takeover", messageID))
	if err != nil {
		return err
	}
	body, err := jsonv2.Marshal(append(entries, diagnostic))
	if err != nil {
		return err
	}
	stmt, _, err := conn.Prepare(`UPDATE member_runs SET cleanup_diagnostics_json=?1
		WHERE run_id=?2 AND owner_epoch=?3 AND owner_kind='reconciler'`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindText(1, string(body)), stmt.BindInt64(2, run.RunID), stmt.BindInt64(3, run.OwnerEpoch+1)); err != nil {
		return err
	}
	if err := stmt.Exec(); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return errors.New("recovery takeover lost the diagnostic owner")
	}
	return nil
}

func RecoverMemberUnderPaneLock(conn *sqlite3.Conn, databaseURL string, expected broker.RunRecord,
	placement broker.Placement, deadline time.Time, held *panelock.PaneLock,
) (RecoveryCompletion, error) {
	return RecoverMemberWithHeldPaneLock(conn, databaseURL, expected, placement, deadline, held, nativeRecoveryHost{})
}

func RecoverMemberWithHeldPaneLock(conn *sqlite3.Conn, databaseURL string, expected broker.RunRecord,
	placement broker.Placement, deadline time.Time, held *panelock.PaneLock, recovery RecoveryHost,
) (_ RecoveryCompletion, err error) {
	start := recovery.Now()
	deadlines := NewShutdownDeadlines(start, time.Second).Clipped(deadline)
	if !conn.GetAutocommit() {
		return RecoveryCompletion{}, errors.New("member recovery requires an idle SQLite connection")
	}
	if err := checkRecoveryDeadline(start, deadline); err != nil {
		return RecoveryCompletion{}, err
	}
	checkPane := func() error {
		return checkRecoveryPane(databaseURL, expected, placement, held)
	}
	var run broker.RunRecord
	var lock *artifact.RunLock
	var loss *artifact.ArtifactLoss
	defer func() {
		if lock != nil {
			err = errors.Join(err, lock.Close())
		}
	}()
	if err := storage.WithBudget(conn, deadline, func() (err error) {
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		current, recordedPlacement, err := readRecoverySnapshot(conn, expected)
		if err != nil {
			return err
		}
		if !stableRunIdentityEqual(current, expected) || !sameRecoveryPlacement(recordedPlacement, &placement) {
			return errors.New("borrowed recovery starting identity mismatch")
		}
		if err := checkPane(); err != nil {
			return err
		}
		run = current
		if recoveryRunSettled(run) || run.OwnerKind == "creator" {
			return nil
		}
		lock, loss, err = artifact.AcquireRecoveryLock(conn, run.Owner())
		return err
	}); err != nil {
		return RecoveryCompletion{}, err
	}
	if err := checkRecoveryDeadline(recovery.Now(), deadline); err != nil {
		return RecoveryCompletion{}, err
	}
	if recoveryRunSettled(run) {
		return recoveryCompletion(run, Recovered)
	}
	if lock == nil && loss == nil {
		return recoveryCompletion(run, LiveOrUnreachable)
	}
	process, err := recoveryProcess(run.OwnerPID, run.OwnerStartIdentity)
	if err != nil {
		return RecoveryCompletion{}, err
	}
	evidence, err := recovery.ProcessEvidence(process, deadline)
	if err != nil {
		return RecoveryCompletion{}, err
	}
	health, err := recovery.Health(run, deadline)
	if err != nil {
		return RecoveryCompletion{}, err
	}
	if !health.Matching && strings.TrimSpace(health.Reason) == "" {
		return RecoveryCompletion{}, errors.New("health uncertainty requires a diagnostic")
	}
	if evidence != ProcessTerminated || health.Matching {
		return recoveryCompletion(run, LiveOrUnreachable)
	}
	if err := checkRecoveryDeadline(recovery.Now(), deadline); err != nil {
		return RecoveryCompletion{}, err
	}
	process, err = recovery.CurrentProcess()
	if err != nil {
		return RecoveryCompletion{}, err
	}
	if err := checkRecoveryDeadline(recovery.Now(), deadline); err != nil {
		return RecoveryCompletion{}, err
	}
	recheck := func(conn *sqlite3.Conn) (broker.RunRecord, error) {
		if err := checkPane(); err != nil {
			return broker.RunRecord{}, err
		}
		return checkRecoverySnapshot(conn, run, &placement)
	}
	if loss != nil {
		return reconcileMissingRuntime(conn, process, *loss, deadline, recheck, recovery)
	}
	current, err := claimRetainedRuntime(conn, process, lock, deadline, recheck, recovery)
	if err != nil {
		return RecoveryCompletion{}, err
	}
	if recoveryRunSettled(current) {
		return recoveryCompletion(current, Recovered)
	}
	return reconcileRetainedRuntime(conn, current, &placement, lock, recovery, deadlines, deadline)
}

func claimRetainedRuntime(conn *sqlite3.Conn, process host.ProcessIdentity, lock *artifact.RunLock, deadline time.Time,
	recheck func(*sqlite3.Conn) (broker.RunRecord, error), recovery RecoveryHost,
) (broker.RunRecord, error) {
	var next broker.RunRecord
	err := storage.WithBudget(conn, deadline, func() (err error) {
		tx, err := conn.BeginImmediate()
		if err != nil {
			return err
		}
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		current, err := recheck(conn)
		if err != nil {
			return err
		}
		next = current
		if !recoveryRunSettled(current) {
			if err := lock.Validate(conn, current.Owner()); err != nil {
				return err
			}
			next, err = advanceRecoveryOwner(conn, current, process)
			if err != nil {
				return err
			}
			if err := lock.Validate(conn, next.Owner()); err != nil {
				return err
			}
		}
		if err := checkRecoveryDeadline(recovery.Now(), deadline); err != nil {
			return err
		}
		return tx.Commit()
	})
	if err != nil {
		return broker.RunRecord{}, err
	}
	return next, nil
}

func checkRecoveryPane(databaseURL string, run broker.RunRecord, placement broker.Placement, held *panelock.PaneLock) error {
	if held == nil {
		return errors.New("member recovery requires a held pane lock")
	}
	path, err := config.DatabasePath(databaseURL)
	if err != nil {
		return err
	}
	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		return err
	}
	canonical, err = filepath.Abs(canonical)
	if err != nil {
		return err
	}
	if canonical != run.DatabaseIdentity.CanonicalPath() {
		return errors.New("recovery pane lock database identity changed")
	}
	return held.ValidateBinding(databaseURL, panelock.Target{
		Backend: placement.Backend, MuxSession: placement.MuxSession, MuxPaneID: placement.MuxPaneID,
	})
}

func checkRecoveryDeadline(now, deadline time.Time) error {
	if !now.Before(deadline) {
		return errRecoveryDeadline
	}
	return nil
}

func recoveryProcess(pid int64, start string) (host.ProcessIdentity, error) {
	if pid <= 0 || pid > math.MaxInt32 || strings.TrimSpace(start) == "" {
		return host.ProcessIdentity{}, errors.New("recorded process generation is invalid")
	}
	return host.ProcessIdentity{PID: int(pid), StartIdentity: start}, nil
}

type nativeRecoveryHost struct{}

func (nativeRecoveryHost) Now() time.Time { return time.Now() }

func (nativeRecoveryHost) WallStamp() string {
	return time.Now().UTC().Format("2006-01-02T15:04:05.000000+00:00")
}

func (nativeRecoveryHost) CurrentProcess() (host.ProcessIdentity, error) {
	current, err := host.InspectProcess(os.Getpid())
	if err != nil {
		return host.ProcessIdentity{}, err
	}
	if current == nil || current.Zombie {
		return host.ProcessIdentity{}, errors.New("reconciler process generation is unavailable")
	}
	return current.Identity, nil
}

func (nativeRecoveryHost) ProcessEvidence(process host.ProcessIdentity, deadline time.Time) (ProcessEvidence, error) {
	if err := checkRecoveryDeadline(time.Now(), deadline); err != nil {
		return ProcessUnknown, err
	}
	current, err := host.InspectProcess(process.PID)
	if err != nil {
		return ProcessUnknown, nil
	}
	if current == nil || current.Zombie || current.Identity != process {
		return ProcessTerminated, nil
	}
	return ProcessAlive, nil
}

func (nativeRecoveryHost) Health(run broker.RunRecord, deadline time.Time) (RecoveryHealth, error) {
	if _, err := control.ProbeHealth(run, deadline); err != nil {
		return RecoveryHealth{Reason: err.Error()}, nil
	}
	return RecoveryHealth{Matching: true}, nil
}

func (nativeRecoveryHost) CleanupOwned(run broker.RunRecord, deadlines ShutdownDeadlines) (ShutdownOutcome, error) {
	var child *host.ProcessIdentity
	if run.ChildPID != nil || run.ChildStartIdentity != nil {
		if run.ChildPID == nil || run.ChildStartIdentity == nil {
			return ShutdownOutcome{}, errors.New("recorded child generation is incomplete")
		}
		process, err := recoveryProcess(*run.ChildPID, *run.ChildStartIdentity)
		if err != nil {
			return ShutdownOutcome{}, err
		}
		child = &process
	}
	if err := checkRecoveryDeadline(time.Now(), deadlines.StorageDeadline()); err != nil {
		return ShutdownOutcome{}, err
	}
	result, err := host.RecoverDescendants(child, deadlines.ChildDeadline(), deadlines.StorageDeadline())
	if err != nil {
		return ShutdownOutcome{}, err
	}
	if result.Complete != (len(result.Diagnostics) == 0) {
		return ShutdownOutcome{}, errors.New("inconsistent descendant cleanup outcome")
	}
	return NewShutdownOutcome(nil, result.Diagnostics), nil
}

func (nativeRecoveryHost) UnlinkDescriptor(path string, deadline time.Time) error {
	if err := checkRecoveryDeadline(time.Now(), deadline); err != nil {
		return err
	}
	if err := os.Remove(path); err != nil {
		return fmt.Errorf("descriptor unlink failed: %w", err)
	}
	return nil
}
