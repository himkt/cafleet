//go:build darwin || linux

package lifecycle

import (
	"bytes"
	"context"
	"encoding/json"
	jsonv2 "encoding/json/v2"
	"errors"
	"math"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func terminalRecoveryStatus(status broker.RunStatus) bool {
	return status == "exited" || status == "failed" || status == "lost"
}

func terminalOutcome(conn *sqlite3.Conn, run broker.RunRecord) (_ *broker.RunStatus, err error) {
	stmt, _, err := conn.Prepare(`SELECT kind FROM member_runtime_events WHERE run_id=?1
		AND kind IN ('runner_exited','runner_lost') ORDER BY event_seq DESC LIMIT 1`)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, run.RunID); err != nil {
		return nil, err
	}
	if stmt.Step() {
		switch stmt.ColumnText(0) {
		case "runner_exited":
			return new(broker.RunStatus("exited")), nil
		case "runner_lost":
			return new(broker.RunStatus("lost")), nil
		default:
			return nil, errors.New("unexpected terminal recovery event")
		}
	}
	if err := stmt.Err(); err != nil {
		return nil, err
	}
	if run.RecoveryOriginStatus != nil && terminalRecoveryStatus(*run.RecoveryOriginStatus) {
		return run.RecoveryOriginStatus, nil
	}
	if terminalRecoveryStatus(run.Status) {
		return &run.Status, nil
	}
	return nil, nil
}

func recoveryLoss(conn *sqlite3.Conn, run broker.RunRecord, missing bool, at string) (broker.RunStatus, []broker.ObservedTransition, error) {
	terminal, err := terminalOutcome(conn, run)
	if err != nil {
		return "", nil, err
	}
	if terminal != nil {
		return *terminal, nil, nil
	}
	snapshot, err := broker.GetRuntimeSnapshot(conn, run.RunID)
	if err != nil {
		return "", nil, err
	}
	seq, err := nextRecoveryEventSeq(conn, run.RunID)
	if err != nil {
		return "", nil, err
	}
	var transitions []broker.ObservedTransition
	if snapshot.CurrentInteractionID != nil {
		opening, err := recoveryOpening(conn, *snapshot.CurrentInteractionID)
		if err != nil {
			return "", nil, err
		}
		transitions = append(transitions, broker.ObservedTransition{
			RunID: run.RunID, EventSeq: seq, EpisodeSeq: &opening.EpisodeSeq, Kind: "interaction_closed",
			Classification: &opening.Classification, ObservedAt: at, EvidenceJSON: opening.EvidenceJSON,
			CloseReason: new(broker.InteractionCloseReason("monitor_lost")),
		})
		if seq == math.MaxInt64 {
			return "", nil, errors.New("recovery sequence overflow")
		}
		seq++
	}
	evidence, err := broker.RunEvidence(run, "runtime-recovery", 0)
	if err != nil {
		return "", nil, err
	}
	cause := json.RawMessage(`{"kind":"monitor_lost"}`)
	if missing {
		cause = json.RawMessage(`{"kind":"runtime_path_missing"}`)
	}
	transitions = append(transitions, broker.ObservedTransition{
		RunID: run.RunID, EventSeq: seq, Kind: "runner_lost", ObservedAt: at, EvidenceJSON: evidence, CauseJSON: cause,
	})
	return "lost", transitions, nil
}

func recoveryOpening(conn *sqlite3.Conn, interactionID int64) (_ *broker.InteractionRecord, err error) {
	stmt, _, err := conn.Prepare(`SELECT event_id FROM member_runtime_events
		WHERE interaction_id=?1 ORDER BY event_seq LIMIT 1`)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, interactionID); err != nil {
		return nil, err
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return nil, err
		}
		return nil, errors.New("pending recovery interaction missing")
	}
	view, err := broker.GetEvent(conn, stmt.ColumnInt64(0))
	if err != nil {
		return nil, err
	}
	if view.Interaction == nil || view.Event.Kind != "interaction_opened" {
		return nil, errors.New("pending recovery interaction opening missing")
	}
	return view.Interaction, nil
}

func nextRecoveryEventSeq(conn *sqlite3.Conn, runID int64) (int64, error) {
	latest, err := broker.LatestEventSeq(conn, runID)
	if err != nil {
		return 0, err
	}
	if latest == nil {
		return 1, nil
	}
	if *latest == math.MaxInt64 {
		return 0, errors.New("recovery sequence overflow")
	}
	return *latest + 1, nil
}

func persistRecoveryTransition(conn *sqlite3.Conn, run broker.RunRecord, transition broker.ObservedTransition) error {
	_, inserted, err := broker.PersistTransitionInTransaction(conn, run, transition, broker.PersistenceRecovery)
	if err != nil {
		return err
	}
	if !inserted {
		return errors.New("recovery requires a fresh transition")
	}
	return nil
}

func persistResults(conn *sqlite3.Conn, run broker.RunRecord, results []broker.UnpublishedDeliveryResult, now func() string) error {
	if len(results) == 0 {
		return nil
	}
	evidence, err := broker.RunEvidence(run, "runtime-recovery", 0)
	if err != nil {
		return err
	}
	seq, err := nextRecoveryEventSeq(conn, run.RunID)
	if err != nil {
		return err
	}
	if int64(len(results)-1) > math.MaxInt64-seq {
		return errors.New("recovery sequence overflow")
	}
	type stopped struct {
		Kind broker.StopCause `json:"kind"`
	}
	for index, result := range results {
		var cause *stopped
		if result.Cause != nil {
			cause = &stopped{Kind: *result.Cause}
		}
		payload, err := jsonv2.Marshal(struct {
			Kind    string   `json:"kind"`
			InputID int64    `json:"input_id"`
			Stage   string   `json:"stage"`
			Cause   *stopped `json:"cause,omitempty"`
		}{Kind: "input_delivery_result", InputID: result.InputID, Stage: result.Stage, Cause: cause})
		if err != nil {
			return err
		}
		if err := persistRecoveryTransition(conn, run, broker.ObservedTransition{
			RunID: run.RunID, EventSeq: seq + int64(index), Kind: "input_delivery_result",
			ObservedAt: now(), EvidenceJSON: evidence, CauseJSON: payload,
		}); err != nil {
			return err
		}
	}
	return nil
}

func reconcileMissingRecoveryRows(conn *sqlite3.Conn, run broker.RunRecord, target broker.RunStatus, transitions []broker.ObservedTransition, now func() string) (broker.RunRecord, error) {
	if err := validateRecoveryRowsOwner(conn, run); err != nil {
		return broker.RunRecord{}, err
	}
	diagnostics, err := recoveryDiagnostics(run)
	if err != nil {
		return broker.RunRecord{}, err
	}
	diagnostics = append(diagnostics, json.RawMessage(`"runtime_path_missing"`))
	for _, transition := range transitions {
		if err := persistRecoveryTransition(conn, run, transition); err != nil {
			return broker.RunRecord{}, err
		}
	}
	if err := broker.SettleLostDeferredInTransaction(conn, run); err != nil {
		return broker.RunRecord{}, err
	}
	results, err := broker.UnpublishedDeliveryResults(conn, run.RunID)
	if err != nil {
		return broker.RunRecord{}, err
	}
	if err := persistResults(conn, run, results, now); err != nil {
		return broker.RunRecord{}, err
	}
	return finishRecoveryRows(conn, run, target, diagnostics, now())
}

func publishDeliveryResults(conn *sqlite3.Conn, owner broker.RunOwner, until time.Time, now func() string) (bool, error) {
	return publishRecoveryResults(conn, owner, until, time.Now, now)
}

func publishRecoveryResults(conn *sqlite3.Conn, owner broker.RunOwner, until time.Time, now func() time.Time, stamp func() string) (bool, error) {
	var results []broker.UnpublishedDeliveryResult
	err := recoveryRowsTransaction(conn, until, now, func() (bool, error) {
		run, err := broker.ValidateOwner(conn, owner)
		if err != nil {
			return false, err
		}
		if err := broker.SettleLostDeferredInTransaction(conn, run); err != nil {
			return false, err
		}
		results, err = broker.UnpublishedDeliveryResults(conn, run.RunID)
		if err != nil || len(results) == 0 {
			return false, err
		}
		return true, persistResults(conn, run, results[:1], stamp)
	})
	if err != nil || len(results) == 0 {
		return false, err
	}
	for _, result := range results[1:] {
		err := recoveryRowsTransaction(conn, until, now, func() (bool, error) {
			run, err := broker.ValidateOwner(conn, owner)
			if err != nil {
				return false, err
			}
			return true, persistResults(conn, run, []broker.UnpublishedDeliveryResult{result}, stamp)
		})
		if err != nil {
			return true, err
		}
	}
	return true, nil
}

func finishRecoveryRows(conn *sqlite3.Conn, run broker.RunRecord, target broker.RunStatus, diagnostics []json.RawMessage, endedAt string) (_ broker.RunRecord, err error) {
	if !terminalRecoveryStatus(target) {
		return broker.RunRecord{}, errors.New("recovery completion requires a terminal outcome")
	}
	if err := validateRecoveryRowsOwner(conn, run); err != nil {
		return broker.RunRecord{}, err
	}
	encoded, err := jsonv2.Marshal(diagnostics)
	if err != nil {
		return broker.RunRecord{}, err
	}
	stmt, _, err := conn.Prepare(`UPDATE member_runs SET status=?1, cleanup_state='complete',
		ended_at=COALESCE(ended_at,?2), cleanup_diagnostics_json=?3 WHERE run_id=?4 AND owner_epoch=?5`)
	if err != nil {
		return broker.RunRecord{}, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindText(1, string(target)), stmt.BindText(2, endedAt), stmt.BindText(3, string(encoded)),
		stmt.BindInt64(4, run.RunID), stmt.BindInt64(5, run.OwnerEpoch)); err != nil {
		return broker.RunRecord{}, err
	}
	if err := stmt.Exec(); err != nil {
		return broker.RunRecord{}, err
	}
	if conn.Changes() != 1 {
		return broker.RunRecord{}, errors.New("recovery completion lost ownership")
	}
	return broker.GetRun(conn, run.RunID)
}

func validateRecoveryRowsOwner(conn *sqlite3.Conn, run broker.RunRecord) error {
	if conn.GetAutocommit() || run.OwnerKind != "reconciler" {
		return errors.New("recovery persistence requires reconciler ownership in a transaction")
	}
	current, err := broker.ValidateOwner(conn, run.Owner())
	if err != nil {
		return err
	}
	if !stableRunIdentityEqual(current, run) {
		return errors.New("runtime ownership or placement changed during recovery")
	}
	return nil
}

func reconcileMissingRuntime(conn *sqlite3.Conn, process host.ProcessIdentity, loss artifact.ArtifactLoss,
	deadline time.Time, recheck func(*sqlite3.Conn) (broker.RunRecord, error), recovery RecoveryHost,
) (RecoveryCompletion, error) {
	var result RecoveryCompletion
	err := recoveryRowsTransaction(conn, deadline, recovery.Now, func() (bool, error) {
		current, err := recheck(conn)
		if err != nil {
			return false, err
		}
		if recoveryRunSettled(current) {
			result, err = recoveryCompletion(current, Recovered)
			return true, err
		}
		_, observed, err := artifact.RecoveryPaths(conn, current)
		if err != nil {
			return false, err
		}
		if observed == nil || loss.Kind != observed.Kind || !bytes.Equal(loss.Identity, observed.Identity) {
			result, err = recoveryCompletion(current, LiveOrUnreachable)
			return false, err
		}
		target, transitions, err := recoveryLoss(conn, current, true, recovery.WallStamp())
		if err != nil {
			return false, err
		}
		run, err := advanceRecoveryOwner(conn, current, process)
		if err != nil {
			return false, err
		}
		run, err = reconcileMissingRecoveryRows(conn, run, target, transitions, recovery.WallStamp)
		if err != nil {
			return false, err
		}
		result, err = recoveryCompletion(run, Recovered)
		return true, err
	})
	if err != nil {
		return RecoveryCompletion{}, err
	}
	return result, nil
}

func reconcileRetainedRuntime(conn *sqlite3.Conn, run broker.RunRecord, placement *broker.Placement,
	lock *artifact.RunLock, recovery RecoveryHost, deadlines ShutdownDeadlines, deadline time.Time,
) (RecoveryCompletion, error) {
	result, err := recoveryCompletion(run, Recovering)
	if err != nil {
		return RecoveryCompletion{}, err
	}
	err = performRetainedRecovery(conn, &result, placement, lock, recovery, deadlines, deadline)
	if err == nil {
		return result, nil
	}
	if errors.Is(err, errRecoveryDeadline) || errors.Is(err, context.DeadlineExceeded) || !recovery.Now().Before(deadline) {
		if diagnosticErr := appendRecoveryDiagnostic(&result.Report, err.Error()); diagnosticErr != nil {
			return RecoveryCompletion{}, errors.Join(err, diagnosticErr)
		}
		return result, nil
	}
	return RecoveryCompletion{}, err
}

func performRetainedRecovery(conn *sqlite3.Conn, result *RecoveryCompletion, placement *broker.Placement,
	lock *artifact.RunLock, recovery RecoveryHost, deadlines ShutdownDeadlines, deadline time.Time,
) (err error) {
	if err := checkRecoveryDeadline(recovery.Now(), deadline); err != nil {
		return err
	}
	run := result.Run
	descriptor, err := artifact.PinRecoveryDescriptor(conn, run, lock, deadline)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, descriptor.Close()) }()
	var target broker.RunStatus
	var transitions []broker.ObservedTransition
	if err := storage.WithBudget(conn, deadline, func() (err error) {
		target, transitions, err = recoveryLoss(conn, run, false, recovery.WallStamp())
		return err
	}); err != nil {
		return err
	}
	for _, transition := range transitions {
		if err := recoveryRowsTransaction(conn, deadline, recovery.Now, func() (bool, error) {
			return true, persistRecoveryTransition(conn, run, transition)
		}); err != nil {
			return err
		}
	}
	settled, err := publishRecoveryResults(conn, run.Owner(), deadline, recovery.Now, recovery.WallStamp)
	if err != nil {
		return err
	}
	cleanup, err := recovery.CleanupOwned(run, deadlines)
	if err != nil {
		return err
	}
	for _, diagnostic := range cleanup.Diagnostics {
		if err := appendRecoveryDiagnostic(&result.Report, diagnostic); err != nil {
			return err
		}
	}
	if cleanup.CleanupState != "complete" {
		return appendRecoveryDiagnostic(&result.Report, "owned recovery cleanup remains incomplete")
	}
	if err := checkRecoveryDeadline(recovery.Now(), deadline); err != nil {
		return err
	}
	if err := storage.WithBudget(conn, deadline, func() error {
		_, err := checkRecoverySnapshot(conn, run, placement)
		return err
	}); err != nil {
		return err
	}
	if err := descriptor.Remove(conn, run, lock, deadline, recovery.UnlinkDescriptor); err != nil {
		return err
	}
	var completed RecoveryCompletion
	err = recoveryRowsTransaction(conn, deadline, recovery.Now, func() (bool, error) {
		current, err := checkRecoverySnapshot(conn, run, placement)
		if err != nil {
			return false, err
		}
		if err := lock.Validate(conn, run.Owner()); err != nil {
			return false, err
		}
		if !settled {
			if err := broker.SettleLostDeferredInTransaction(conn, current); err != nil {
				return false, err
			}
		}
		current, err = finishRecoveryRows(conn, current, target, result.Report.CleanupDiagnostics, recovery.WallStamp())
		if err != nil {
			return false, err
		}
		completed, err = recoveryCompletion(current, Recovered)
		return true, err
	})
	if err == nil {
		*result = completed
	}
	return err
}

func appendRecoveryDiagnostic(report *RecoveryReport, diagnostic string) error {
	value, err := jsonv2.Marshal(diagnostic)
	if err != nil {
		return err
	}
	report.CleanupDiagnostics = append(report.CleanupDiagnostics, value)
	return nil
}

func recoveryRowsTransaction(conn *sqlite3.Conn, until time.Time, now func() time.Time, work func() (bool, error)) error {
	if err := checkRecoveryDeadline(now(), until); err != nil {
		return err
	}
	return storage.WithBudget(conn, until, func() (err error) {
		tx, err := conn.BeginImmediate()
		if err != nil {
			return err
		}
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		commit, err := work()
		if err != nil {
			return err
		}
		if err := checkRecoveryDeadline(now(), until); err != nil {
			return err
		}
		if !commit {
			return nil
		}
		return tx.Commit()
	})
}
