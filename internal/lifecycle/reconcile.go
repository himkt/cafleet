package lifecycle

import (
	"errors"
	"reflect"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/ncruces/go-sqlite3"
)

var ErrInvalidEvidence = errors.New("a nonblank evidence reference of 1-2048 UTF-8 bytes without control characters is required")

func ValidateEvidenceReference(value string) error {
	if strings.TrimSpace(value) == "" || len(value) > 2048 || !utf8.ValidString(value) ||
		strings.IndexFunc(value, func(r rune) bool { return r <= 0x1f || r == 0x7f }) >= 0 {
		return ErrInvalidEvidence
	}
	return nil
}

type receiptTarget struct {
	input     broker.InputOperation
	run       broker.RunRecord
	placement *broker.Placement
}

func ReconcileInput(conn *sqlite3.Conn, settings InputSettings, inputID int64,
	disposition broker.InputDisposition, evidenceRef string, deadline time.Time) (broker.InputOperation, error) {
	return ReconcileInputWithHost(conn, settings, inputID, disposition, evidenceRef, deadline, NativeInputHost())
}

func ReconcileInputWithHost(conn *sqlite3.Conn, settings InputSettings, inputID int64,
	disposition broker.InputDisposition, evidenceRef string, deadline time.Time,
	host InputCommandHost) (broker.InputOperation, error) {
	var inputContext InputContext
	if inputID > 0 {
		inputContext.InputID = &inputID
	}
	recorded, err := reconcileInput(conn, settings, inputID, disposition, evidenceRef, deadline, host, &inputContext)
	if err != nil {
		return broker.InputOperation{}, inputContext.Failure(err)
	}
	return recorded, nil
}

func reconcileInput(conn *sqlite3.Conn, settings InputSettings, inputID int64, disposition broker.InputDisposition,
	evidenceRef string, deadline time.Time, host InputCommandHost, inputContext *InputContext) (_ broker.InputOperation, err error) {
	deadline, err = InheritedInputDeadline(conn, deadline, host.Now)
	if err != nil {
		return broker.InputOperation{}, err
	}
	if inputID <= 0 {
		return broker.InputOperation{}, errors.New("positive reconciliation input ID required")
	}
	if strings.TrimSpace(evidenceRef) == "" {
		return broker.InputOperation{}, errors.New("nonempty reconciliation evidence required")
	}
	target, err := readReceiptTarget(conn, settings, inputID, disposition, deadline, host.Now, inputContext)
	if err != nil {
		return broker.InputOperation{}, err
	}
	if target.input.State == "settled" {
		return target.input, nil
	}
	if err := ValidateEvidenceReference(evidenceRef); err != nil {
		return broker.InputOperation{}, err
	}
	if target.placement == nil {
		return broker.InputOperation{}, errors.New("receipt reconciliation requires the member's live runner; the input stays uncertain")
	}
	sample, err := host.Sample()
	if err != nil {
		return broker.InputOperation{}, err
	}
	expiration, err := clock.Capture(deadline, sample)
	if err != nil {
		if deadlineErr := checkLaunchDeadline(sample.After, deadline); deadlineErr != nil {
			return broker.InputOperation{}, deadlineErr
		}
		return broker.InputOperation{}, err
	}
	if err := checkLaunchDeadline(host.Now(), deadline); err != nil {
		return broker.InputOperation{}, err
	}
	lock, err := host.Lock(settings.DatabaseURL, *target.placement, deadline)
	if err != nil {
		return broker.InputOperation{}, err
	}
	if lock == nil {
		return broker.InputOperation{}, errors.New("receipt pane input remained busy")
	}
	defer func() {
		if closeErr := lock.Close(); closeErr != nil {
			err = errors.Join(err, closeErr)
		}
	}()
	return reconcileHeldReceipt(conn, settings, target, disposition, evidenceRef, deadline, expiration, host, lock)
}

func readReceiptTarget(conn *sqlite3.Conn, settings InputSettings, inputID int64, disposition broker.InputDisposition,
	deadline time.Time, now func() time.Time, inputContext *InputContext) (receiptTarget, error) {
	var target receiptTarget
	err := withReceiptSnapshot(conn, deadline, now, func() error {
		if err := validateReceiptDatabase(conn, settings); err != nil {
			return err
		}
		input, err := broker.GetInput(conn, inputID)
		if err != nil {
			return err
		}
		inputContext.RunID, inputContext.OperationKey = &input.RunID, &input.OperationKey
		recordedRun, err := broker.GetRun(conn, input.RunID)
		if err != nil {
			return err
		}
		run, err := broker.ValidateOwner(conn, recordedRun.Owner())
		if err != nil {
			return err
		}
		target.input, target.run = input, run
		if input.State == "settled" {
			if input.Disposition == nil || *input.Disposition != disposition {
				return errors.New("settled input disposition changed")
			}
			return nil
		}
		target.placement, err = recordedReceiptPlacement(conn, run)
		return err
	})
	return target, err
}

func reconcileHeldReceipt(conn *sqlite3.Conn, settings InputSettings, target receiptTarget,
	disposition broker.InputDisposition, evidenceRef string, deadline time.Time, expiration uint64,
	host InputCommandHost, lock InputPaneLock) (broker.InputOperation, error) {
	read := func() (broker.InputOperation, error) {
		return target.readPinned(conn, settings, lock, deadline, host.Now)
	}
	requireOriginal := func() error {
		current, err := read()
		if err != nil {
			return err
		}
		if current.State != target.input.State {
			return errors.New("settlement CAS failed")
		}
		return nil
	}
	exchange := func(request control.InputRequest) (control.InputReply, error) {
		if err := checkLaunchDeadline(host.Now(), deadline); err != nil {
			return control.InputReply{}, err
		}
		return host.Exchange(target.run, request, deadline)
	}
	if err := requireOriginal(); err != nil {
		return broker.InputOperation{}, err
	}
	if err := VerifyInputHealth(host, target.run, deadline); err != nil {
		return broker.InputOperation{}, err
	}
	if err := requireOriginal(); err != nil {
		return broker.InputOperation{}, err
	}

	inputID := target.input.InputID
	base := control.InputRequest{Kind: "receipt", Identity: artifact.ControlIdentityFromRun(target.run), ExpiresAtMonoNS: expiration}
	query := base
	query.Action, query.OperationKey = "query", target.input.OperationKey
	reply, err := exchange(query)
	if err != nil {
		return broker.InputOperation{}, err
	}
	if !matchesReceiptReply(reply, "present", inputID) {
		return broker.InputOperation{}, errors.New("receipt query has no matching durable input identity")
	}
	if err := requireOriginal(); err != nil {
		return broker.InputOperation{}, err
	}

	reconcile := base
	reconcile.Action, reconcile.InputID = "reconcile", inputID
	reconcile.ExpectedState, reconcile.Disposition, reconcile.EvidenceRef = target.input.State, disposition, evidenceRef
	reply, err = exchange(reconcile)
	if err != nil {
		return broker.InputOperation{}, err
	}
	if !matchesReceiptReply(reply, "settled", inputID) {
		return broker.InputOperation{}, errors.New("control reply kind or request identity mismatch")
	}
	settled, err := read()
	if err != nil {
		return broker.InputOperation{}, err
	}
	if settled.State != "settled" ||
		settled.Disposition == nil || *settled.Disposition != disposition ||
		settled.EvidenceRef == nil || *settled.EvidenceRef != evidenceRef {
		return broker.InputOperation{}, errors.New("receipt settlement acknowledgment has no matching durable settlement")
	}
	retire := base
	retire.Action, retire.InputID = "retire", inputID
	reply, err = exchange(retire)
	if err != nil {
		return broker.InputOperation{}, err
	}
	if !matchesReceiptReply(reply, "retired", inputID) {
		return broker.InputOperation{}, errors.New("control reply kind or request identity mismatch")
	}
	recorded, err := read()
	if err != nil {
		return broker.InputOperation{}, err
	}
	if !reflect.DeepEqual(recorded, settled) {
		return broker.InputOperation{}, errors.New("receipt changed after retirement")
	}
	return recorded, nil
}

func (target receiptTarget) readPinned(conn *sqlite3.Conn, settings InputSettings, lock InputPaneLock,
	deadline time.Time, now func() time.Time) (broker.InputOperation, error) {
	var input broker.InputOperation
	err := withReceiptSnapshot(conn, deadline, now, func() error {
		if err := ValidateInputBinding(settings, *target.placement, lock); err != nil {
			return err
		}
		if err := validateReceiptDatabase(conn, settings); err != nil {
			return err
		}
		current, err := broker.ValidateOwner(conn, target.run.Owner())
		if err != nil {
			return err
		}
		if !stableRunIdentityEqual(current, target.run) {
			return errors.New("receipt run identity changed")
		}
		placement, err := recordedReceiptPlacement(conn, current)
		if err != nil {
			return err
		}
		if !sameRecoveryPlacement(placement, target.placement) {
			return errors.New("receipt member placement changed")
		}
		if _, err := artifact.ValidateRunPaths(conn, current); err != nil {
			return err
		}
		input, err = broker.GetInput(conn, target.input.InputID)
		if err != nil {
			return err
		}
		if !sameReceiptIdentity(input, target.input) {
			return errors.New("receipt immutable input identity changed")
		}
		return nil
	})
	return input, err
}

func withReceiptSnapshot(conn *sqlite3.Conn, deadline time.Time, now func() time.Time, read func() error) error {
	return inputDatabaseBudget(conn, deadline, now, func() (err error) {
		if !conn.GetAutocommit() {
			return errors.New("receipt reconciliation requires an idle SQLite connection")
		}
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		if err := read(); err != nil {
			return err
		}
		if err := checkLaunchDeadline(now(), deadline); err != nil {
			return err
		}
		return tx.Commit()
	})
}

func validateReceiptDatabase(conn *sqlite3.Conn, settings InputSettings) error {
	return ValidateInputDatabase(conn, settings,
		"file-backed receipt database required", "receipt connection and configured database differ")
}

func recordedReceiptPlacement(conn *sqlite3.Conn, run broker.RunRecord) (_ *broker.Placement, err error) {
	placement, err := readRecoveryPlacement(conn, run.MemberID)
	if err != nil || placement != nil {
		return placement, err
	}
	fleet, err := broker.RequireFleet(conn, run.FleetID)
	if err != nil || fleet.DeletedAt != nil {
		return nil, err
	}
	stmt, _, err := conn.Prepare(`SELECT status FROM members WHERE member_id=?1 AND fleet_id=?2`)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindInt64(1, run.MemberID), stmt.BindInt64(2, run.FleetID)); err != nil {
		return nil, err
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return nil, err
		}
		return nil, errors.New("receipt member is absent")
	}
	switch stmt.ColumnText(0) {
	case "active":
		return nil, errors.New("active receipt member requires its recorded placement")
	case "deregistered":
		return nil, nil
	default:
		return nil, errors.New("receipt member status changed during the snapshot")
	}
}

func sameReceiptIdentity(a, b broker.InputOperation) bool {
	return a.InputID == b.InputID && a.RunID == b.RunID && a.OperationKey == b.OperationKey &&
		a.Kind == b.Kind && a.PayloadDigest == b.PayloadDigest && a.CreatedAt == b.CreatedAt
}

func matchesReceiptReply(reply control.InputReply, status string, inputID int64) bool {
	return reply.Receipt != nil && reply.Receipt.Status == status &&
		reply.Receipt.InputID != nil && *reply.Receipt.InputID == inputID
}
