package lifecycle

import (
	"context"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"path/filepath"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type InputSettings struct {
	DatabaseURL         string
	ExplicitDatabaseURL *string
}

type SubmitInput struct {
	OperationKey, Literal string
	Kind                  broker.InputKind
}

type InputContext struct {
	RunID, InteractionID, InputID *int64
	OperationKey                  *string
}

type InputFailure struct {
	Cause   error
	Context InputContext
}

func (ctx InputContext) Failure(cause error) *InputFailure {
	return &InputFailure{Cause: cause, Context: ctx}
}

func (failure *InputFailure) Error() string {
	ctx := failure.Context
	var fields []string
	for _, item := range [...]struct {
		name string
		id   *int64
	}{{"run_id", ctx.RunID}, {"interaction_id", ctx.InteractionID}, {"input_id", ctx.InputID}} {
		if item.id != nil {
			fields = append(fields, item.name+"="+strconv.FormatInt(*item.id, 10))
		}
	}
	if ctx.OperationKey != nil {
		key, err := jsonv2.Marshal(*ctx.OperationKey, jsontext.AllowInvalidUTF8(true))
		if err != nil {
			panic(fmt.Errorf("encode input operation key: %w", err))
		}
		fields = append(fields, "operation_key="+string(key))
	}
	if len(fields) == 0 {
		return failure.Cause.Error()
	}
	return failure.Cause.Error() + "\n" + strings.Join(fields, " ")
}

func (failure *InputFailure) Unwrap() error { return failure.Cause }

type InputPaneLock interface {
	ValidateBinding(databaseURL string, target panelock.Target) error
	Release() error
	ReacquireWithin(deadline time.Time) (bool, error)
	Close() error
}

type InputCommandHost interface {
	Now() time.Time
	WallStamp() string
	Sample() (clock.Sample, error)
	Lock(databaseURL string, placement broker.Placement, deadline time.Time) (InputPaneLock, error)
	Health(run broker.RunRecord, deadline time.Time) (control.HealthSnapshot, error)
	Exchange(run broker.RunRecord, request control.InputRequest, deadline time.Time) (control.InputReply, error)
}

type nativeInputHost struct{}

func NativeInputHost() InputCommandHost { return nativeInputHost{} }

func (nativeInputHost) Now() time.Time                { return time.Now() }
func (nativeInputHost) WallStamp() string             { return (nativeRecoveryHost{}).WallStamp() }
func (nativeInputHost) Sample() (clock.Sample, error) { return clock.Now() }
func (nativeInputHost) Lock(url string, placement broker.Placement, deadline time.Time) (InputPaneLock, error) {
	lock, err := panelock.AcquirePane(url, InputLockTarget(placement), deadline)
	if lock == nil {
		return nil, err
	}
	return lock, err
}

func (nativeInputHost) Health(run broker.RunRecord, deadline time.Time) (control.HealthSnapshot, error) {
	return control.ProbeHealth(run, deadline)
}

func (nativeInputHost) Exchange(run broker.RunRecord, request control.InputRequest, deadline time.Time) (control.InputReply, error) {
	frame, err := control.EncodeInputRequest(request)
	if err != nil {
		return control.InputReply{}, err
	}
	paths, err := artifact.ForRun(run.DatabaseIdentity, run.RunID)
	if err != nil {
		return control.InputReply{}, err
	}
	client, err := control.Connect(paths.ControlSocket, deadline)
	if err != nil {
		return control.InputReply{}, err
	}
	defer client.Close()
	const frameHeaderBytes = 4
	reply, err := client.Exchange(frame[frameHeaderBytes:], deadline)
	if err != nil {
		return control.InputReply{}, err
	}
	return control.DecodeInputReply(reply.Body, request)
}

func InputLockTarget(placement broker.Placement) panelock.Target {
	return panelock.Target{Backend: placement.Backend, MuxSession: placement.MuxSession, MuxPaneID: placement.MuxPaneID}
}

func ValidateInputBinding(settings InputSettings, placement broker.Placement, lock InputPaneLock) error {
	return lock.ValidateBinding(settings.DatabaseURL, InputLockTarget(placement))
}

func InheritedInputDeadline(conn *sqlite3.Conn, deadline time.Time, now func() time.Time) (time.Time, error) {
	if inherited, ok := conn.GetInterrupt().Deadline(); ok && inherited.Before(deadline) {
		deadline = inherited
	}
	if err := checkLaunchDeadline(now(), deadline); err != nil {
		return time.Time{}, err
	}
	return deadline, conn.GetInterrupt().Err()
}

func ValidateInputDatabase(conn *sqlite3.Conn, settings InputSettings, memoryMessage, mismatchMessage string) error {
	selected := conn.Filename("main").Database()
	if selected == "" {
		return errors.New(memoryMessage)
	}
	configured, err := config.DatabasePath(settings.DatabaseURL)
	if err != nil {
		return err
	}
	selected, err = filepath.EvalSymlinks(selected)
	if err != nil {
		return err
	}
	configured, err = filepath.EvalSymlinks(configured)
	if err != nil {
		return err
	}
	configured, err = filepath.Abs(configured)
	if err != nil {
		return err
	}
	if selected != configured {
		return errors.New(mismatchMessage)
	}
	return nil
}

func VerifyInputHealth(host InputCommandHost, run broker.RunRecord, deadline time.Time) error {
	if err := checkLaunchDeadline(host.Now(), deadline); err != nil {
		return err
	}
	observation, err := host.Health(run, deadline)
	if err != nil {
		return err
	}
	if !observation.Identity.Same(artifact.ControlIdentityFromRun(run)) {
		return errors.New("runner health identity mismatch")
	}
	return checkLaunchDeadline(host.Now(), deadline)
}

func PersistInputHealth(conn *sqlite3.Conn, settings InputSettings, run broker.RunRecord, placement broker.Placement, lock InputPaneLock, deadline time.Time, host InputCommandHost) error {
	return inputDatabaseBudget(conn, deadline, host.Now, func() error {
		return launchTransaction(conn, func() error {
			if err := validateLockedSubmission(conn, settings, run, placement, lock); err != nil {
				return err
			}
			stamp := host.WallStamp()
			if _, err := clock.ParseRFC3339(stamp); err != nil {
				return err
			}
			err := execLaunchStatement(conn, `UPDATE member_runs SET last_health_at=?1 WHERE run_id=?2 AND owner_epoch=?3`, func(stmt *sqlite3.Stmt) error {
				return errors.Join(stmt.BindText(1, stamp), stmt.BindInt64(2, run.RunID), stmt.BindInt64(3, run.OwnerEpoch))
			})
			if err != nil {
				return err
			}
			if conn.Changes() != 1 {
				return errors.New("submission health ownership changed")
			}
			return checkLaunchDeadline(host.Now(), deadline)
		})
	})
}

func ValidateSubmissionTarget(conn *sqlite3.Conn, settings InputSettings, expected broker.RunRecord, placement broker.Placement) error {
	if err := ValidateInputDatabase(conn, settings, "file-backed input database required", "submission connection and configured database differ"); err != nil {
		return err
	}
	current, err := broker.ValidateOwner(conn, expected.Owner())
	if err != nil {
		return err
	}
	if !stableRunIdentityEqual(current, expected) || current.Status != "running" || current.OwnerKind != "runner" ||
		!sameRecoveryValue(current.NativeVersion, expected.NativeVersion) {
		return errors.New("submission run identity changed")
	}
	member, err := broker.ActiveMember(conn, expected.MemberID)
	if err != nil {
		return err
	}
	if member.FleetID != expected.FleetID {
		return errors.New("input member is inactive")
	}
	if member.Kind != "member" || !samePressPlacement(member.Placement, placement) {
		return errors.New("submission member placement changed")
	}
	_, err = artifact.ValidateRunPaths(conn, current)
	return err
}

func validateLockedSubmission(conn *sqlite3.Conn, settings InputSettings, run broker.RunRecord, placement broker.Placement, lock InputPaneLock) error {
	if err := ValidateInputBinding(settings, placement, lock); err != nil {
		return err
	}
	return ValidateSubmissionTarget(conn, settings, run, placement)
}

func inputDatabaseBudget(conn *sqlite3.Conn, deadline time.Time, now func() time.Time, work func() error) error {
	deadline, err := InheritedInputDeadline(conn, deadline, now)
	if err != nil {
		return err
	}
	err = storage.WithBudget(conn, deadline, work)
	if errors.Is(err, context.DeadlineExceeded) || errors.Is(err, sqlite3.INTERRUPT) && !now().Before(deadline) {
		return errors.New("operation exceeded its deadline")
	}
	return err
}

func submissionContext(runID int64, request SubmitInput) InputContext {
	return InputContext{RunID: &runID, OperationKey: &request.OperationKey}
}

func FindSubmission(conn *sqlite3.Conn, identity artifact.ControlIdentity, request SubmitInput,
	deadline time.Time, now func() time.Time,
) (*broker.InputOperation, error) {
	ctx := submissionContext(identity.RunID, request)
	deadline, err := InheritedInputDeadline(conn, deadline, now)
	if err != nil {
		return nil, ctx.Failure(err)
	}
	if !utf8.ValidString(request.OperationKey) || strings.TrimSpace(request.OperationKey) == "" {
		return nil, ctx.Failure(errors.New("a nonblank operation key is required"))
	}
	if identity.RunID <= 0 || !panelock.ValidInput(request.Literal) {
		return nil, ctx.Failure(errors.New("ordinary submission requires a positive run and one nonblank line without control characters"))
	}
	digest, err := broker.InputPayloadDigest(identity.RunID, request.Kind, request.Literal)
	if err != nil {
		return nil, ctx.Failure(err)
	}
	var retained *broker.InputOperation
	err = inputReadBudget(conn, deadline, now, func() error {
		run, err := broker.GetRun(conn, identity.RunID)
		if err != nil {
			return err
		}
		selected, err := storage.ReadIdentity(conn)
		if err != nil {
			return err
		}
		if !selected.Same(run.DatabaseIdentity) {
			return errors.New("invalid stored value for member_runs.database_identity_json: selected database identity mismatch")
		}
		if run.DatabaseIdentityJSON != string(identity.DatabaseIdentityJSON) {
			return errors.New("submission database identity mismatch")
		}
		retained, err = broker.FindInput(conn, identity.RunID, request.OperationKey)
		if err != nil {
			return err
		}
		if retained != nil {
			ctx.InputID = &retained.InputID
			if retained.Kind != request.Kind || retained.PayloadDigest != digest {
				return errors.New("conflicting input operation key reuse")
			}
		}
		return checkLaunchDeadline(now(), deadline)
	})
	if err != nil {
		return nil, ctx.Failure(err)
	}
	return retained, nil
}

func inputReadBudget(conn *sqlite3.Conn, deadline time.Time, now func() time.Time, work func() error) error {
	return inputDatabaseBudget(conn, deadline, now, func() (err error) {
		if conn.GetAutocommit() {
			tx := conn.Begin()
			defer func() { err = errors.Join(err, tx.Rollback()) }()
		}
		if err := work(); err != nil {
			return err
		}
		return conn.GetInterrupt().Err()
	})
}

func SubmitWrappedInput(conn *sqlite3.Conn, settings InputSettings, expected broker.RunRecord,
	placement broker.Placement, request SubmitInput, deadline time.Time,
) (control.InputSubmission, error) {
	return SubmitWrappedInputWithHost(conn, settings, expected, placement, request, deadline, NativeInputHost())
}

func SubmitWrappedInputWithHost(conn *sqlite3.Conn, settings InputSettings, expected broker.RunRecord,
	placement broker.Placement, request SubmitInput, deadline time.Time, inputHost InputCommandHost,
) (submission control.InputSubmission, err error) {
	ctx := submissionContext(expected.RunID, request)
	defer func() {
		if err != nil {
			var existing *InputFailure
			if !errors.As(err, &existing) {
				err = ctx.Failure(err)
			}
		}
	}()
	deadline, err = InheritedInputDeadline(conn, deadline, inputHost.Now)
	if err != nil {
		return control.InputSubmission{}, err
	}
	identity := artifact.ControlIdentityFromRun(expected)
	retained, err := FindSubmission(conn, identity, request, deadline, inputHost.Now)
	if err != nil {
		return control.InputSubmission{}, err
	}
	if retained != nil {
		ctx.InputID = &retained.InputID
		if historical, ok := historicalSubmission(*retained); ok {
			return historical, nil
		}
	}
	if err := inputReadBudget(conn, deadline, inputHost.Now, func() error {
		return ValidateSubmissionTarget(conn, settings, expected, placement)
	}); err != nil {
		return control.InputSubmission{}, err
	}
	sample, err := inputHost.Sample()
	if err != nil {
		return control.InputSubmission{}, err
	}
	if err := checkLaunchDeadline(sample.After, deadline); err != nil {
		return control.InputSubmission{}, err
	}
	expiration, err := clock.Capture(deadline, sample)
	if err != nil {
		return control.InputSubmission{}, err
	}
	lock, err := inputHost.Lock(settings.DatabaseURL, placement, deadline)
	if err != nil {
		return control.InputSubmission{}, err
	}
	if lock == nil {
		return control.InputSubmission{}, errors.New("pane input remained busy before submission")
	}
	defer func() {
		if closeErr := lock.Close(); closeErr != nil {
			submission = control.InputSubmission{}
			err = errors.Join(err, closeErr)
		}
	}()
	retained, err = FindSubmission(conn, identity, request, deadline, inputHost.Now)
	if err != nil {
		return control.InputSubmission{}, err
	}
	if retained != nil {
		ctx.InputID = &retained.InputID
		if historical, ok := historicalSubmission(*retained); ok {
			return historical, nil
		}
	}
	validate := func() error { return validateLockedSubmission(conn, settings, expected, placement, lock) }
	if err := inputReadBudget(conn, deadline, inputHost.Now, validate); err != nil {
		return control.InputSubmission{}, err
	}
	if err := VerifyInputHealth(inputHost, expected, deadline); err != nil {
		return control.InputSubmission{}, err
	}
	if err := PersistInputHealth(conn, settings, expected, placement, lock, deadline, inputHost); err != nil {
		return control.InputSubmission{}, err
	}
	if err := ValidateInputBinding(settings, placement, lock); err != nil {
		return control.InputSubmission{}, err
	}
	if err := checkLaunchDeadline(inputHost.Now(), deadline); err != nil {
		return control.InputSubmission{}, err
	}
	if err := lock.Release(); err != nil {
		return control.InputSubmission{}, err
	}
	wire := control.InputRequest{
		Identity: identity, ExpiresAtMonoNS: expiration, Kind: "submit_" + string(request.Kind),
		OperationKey: request.OperationKey, Literal: request.Literal,
	}
	var reply control.InputReply
	if err := host.WithDeferredTermination(func() error {
		var exchangeErr error
		reply, exchangeErr = inputHost.Exchange(expected, wire, deadline)
		return exchangeErr
	}); err != nil {
		return control.InputSubmission{}, err
	}
	if reply.Submission == nil {
		return control.InputSubmission{}, errors.New("ordinary submission requires a submission reply")
	}
	return verifySubmissionReply(conn, reply, identity, request, deadline, inputHost, lock, settings, validate, &ctx)
}

func verifySubmissionReply(conn *sqlite3.Conn, reply control.InputReply, identity artifact.ControlIdentity,
	request SubmitInput, deadline time.Time, inputHost InputCommandHost, lock InputPaneLock, settings InputSettings,
	validate func() error, ctx *InputContext,
) (control.InputSubmission, error) {
	recorded, err := FindSubmission(conn, identity, request, deadline, inputHost.Now)
	if err != nil {
		return control.InputSubmission{}, err
	}
	ctx.InputID = nil
	if recorded != nil {
		ctx.InputID = &recorded.InputID
	}
	result := *reply.Submission
	runnerOwned := result.Status == "accepted" || result.Status == "queued"
	bookkeeping := inputHost.Now().Add(time.Second)
	if deadline.After(bookkeeping) {
		bookkeeping = deadline
	}
	reacquired, err := lock.ReacquireWithin(bookkeeping)
	if err != nil {
		return control.InputSubmission{}, err
	}
	if !reacquired && !runnerOwned {
		return control.InputSubmission{}, submissionBusyError(result.Status, ctx.InputID, settings.ExplicitDatabaseURL)
	}
	validationDeadline := deadline
	if runnerOwned {
		validationDeadline = bookkeeping
		if grace := inputHost.Now().Add(time.Second); grace.After(validationDeadline) {
			validationDeadline = grace
		}
	}
	if err := inputReadBudget(conn, validationDeadline, inputHost.Now, validate); err != nil {
		return control.InputSubmission{}, err
	}
	if _, err := control.EncodeInputReply(reply, nil); err != nil {
		return control.InputSubmission{}, err
	}
	if err := checkSubmissionReceipt(result, recorded); err != nil {
		return control.InputSubmission{}, err
	}
	if !runnerOwned {
		if err := checkLaunchDeadline(inputHost.Now(), deadline); err != nil {
			return control.InputSubmission{}, err
		}
	}
	return result, nil
}

func historicalSubmission(input broker.InputOperation) (control.InputSubmission, bool) {
	delivery := input.Delivery()
	result := control.InputSubmission{InputID: &input.InputID, Delivery: &delivery}
	switch input.State {
	case "ready":
		if input.DeferredAt == nil {
			return control.InputSubmission{}, false
		}
		result.Status, result.Stage, result.Reason = "queued", "zero_bytes", input.DeferReason
	case "accepted":
		result.Status, result.Stage = "accepted", "submitted"
	case "in_progress", "uncertain":
		result.Status, result.Stage, result.Reason = "uncertain", "unknown", (*string)(input.StopCause)
	case "settled":
		if input.Disposition != nil && *input.Disposition == "submitted" {
			result.Status, result.Stage = "accepted", "submitted"
		} else {
			reason := "input operation key is consumed"
			result.Status, result.Stage, result.Reason = "rejected", "zero_bytes", &reason
		}
	default:
		panic("unvalidated historical input state")
	}
	return result, true
}

func checkSubmissionReceipt(reply control.InputSubmission, durable *broker.InputOperation) error {
	if reply.InputID == nil && durable == nil {
		if (reply.Status == "held" || reply.Status == "rejected") && reply.Stage == "zero_bytes" {
			return nil
		}
		return errors.New("submission outcome requires a durable input identity")
	}
	if reply.InputID == nil || durable == nil {
		return errors.New("submission reply has no matching durable input")
	}
	if *reply.InputID != durable.InputID {
		return errors.New("submission reply input identity mismatch")
	}
	contradiction := errors.New("submission reply contradicts durable state")
	if reply.Delivery == nil {
		return contradiction
	}
	if reply.Status == "queued" {
		if reply.Stage != "zero_bytes" || durable.DeferredAt == nil || durable.DeferReason == nil ||
			!sameRecoveryValue(reply.Reason, durable.DeferReason) || reply.Delivery.Status != "queued" ||
			reply.Delivery.Method != nil || !sameRecoveryValue(reply.Delivery.Reason, durable.DeferReason) {
			return contradiction
		}
		return nil
	}
	settled := durable.State == "settled"
	submitted := durable.Disposition != nil && *durable.Disposition == "submitted"
	var agrees bool
	switch reply.Status {
	case "accepted":
		agrees = reply.Stage == "submitted" && (durable.State == "accepted" || settled && submitted)
	case "uncertain":
		agrees = (durable.State == "in_progress" || durable.State == "uncertain") &&
			sameRecoveryValue(reply.Reason, (*string)(durable.StopCause))
	case "held", "rejected":
		agrees = reply.Stage == "zero_bytes" && (durable.State == "ready" || settled && !submitted)
	}
	projection := durable.Delivery()
	if !agrees || reply.Delivery.Status != projection.Status || !sameRecoveryValue(reply.Delivery.Method, projection.Method) ||
		!sameRecoveryValue(reply.Delivery.Reason, projection.Reason) {
		return contradiction
	}
	return nil
}

func submissionBusyError(status string, inputID *int64, explicit *string) error {
	message := "pane input lock remained busy after the runner reported " + status
	if inputID != nil {
		message += "; inspect the result with cafleet input show " + strconv.FormatInt(*inputID, 10) + " --json"
		if explicit != nil {
			message += " --database-url '" + strings.ReplaceAll(*explicit, "'", `'\''`) + "'"
		}
	}
	return errors.New(message)
}
