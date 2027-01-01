package runner

import (
	"context"
	"errors"
	"os"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/ncruces/go-sqlite3"
)

const (
	runnerIdleTickSleep      = 2 * time.Millisecond
	runnerDeferredRetry      = 100 * time.Millisecond
	runnerHousekeepingPeriod = time.Second
	runnerPreviewDrainBudget = 200 * time.Millisecond
	runnerDeferredBudget     = 5 * time.Second
)

type InputTurnState struct {
	PreviewOccupied, InboxDue, DraftDue, CanStagePreview, AccountingPending bool
	DeferredWork, FinalizingDeferred, DeferredWriting, DeferredClosing      bool
	Reconciliation                                                          bool
	Visibility, Eligibility                                                 string
	DeferredDeadline, DeferredDrainDeadline, ComposerDrainDeadline          *time.Time
}

type InputTurnIO interface {
	Now() time.Time
	State() InputTurnState
	PollControl() error
	TickTransport() (TransportProgress, error)
	PollObservation() error
	HousekeepQueue() error
	TrackMessageEligibility(terminating bool)
	Quiesce(deadline time.Time) (InputDrain, error)
	AdvanceInput(proof *DrainedInput, deadline time.Time) (*control.InputReply, error)
	AdvancePreview(proof *DrainedInput, deadline time.Time) error
	RetryPreviewAccounting()
	InvalidatePreviewChat()
	DeferredPreflight() (blocked bool, err error)
	DeferredTransportFailed()
	PendingAttemptFailed(deadline time.Time, cause error) (*control.InputReply, error)
	ContinueReconciliation(deadline time.Time) (*control.InputReply, error)
	FinishPendingAttempt()
	RecordInputDiagnostic(source, detail string)
	DeferredFailed() bool
	TerminateRequested() bool
	ResizeRequested() bool
	ShutdownDeadlines() lifecycle.ShutdownDeadlines
	ObserveExit() (*lifecycle.ShutdownDeadlines, error)
}

type InputTurnOutcome struct {
	Shutdown   *lifecycle.ShutdownDeadlines
	ClientID   uint64
	Reply      *control.InputReply
	ReplyError error
}

type inputTurnClient struct {
	id       uint64
	deadline time.Time
}

type inputTurnGate struct {
	visibility, eligibility string
}

type InputTurns struct {
	pending        *inputTurnClient
	housekeepingAt time.Time
	deferredAt     time.Time
	deferredGate   inputTurnGate
}

func NewInputTurns() *InputTurns {
	return &InputTurns{}
}

func (turns *InputTurns) AdmitClient(id uint64, deadline time.Time) error {
	if turns.pending != nil {
		return errors.New("an accepted immediate input requires no other attempt in flight")
	}
	if deadline.IsZero() {
		return errors.New("an accepted immediate input requires an absolute deadline")
	}
	turns.pending = &inputTurnClient{id: id, deadline: deadline}
	return nil
}

func (turns *InputTurns) RunTurn(io InputTurnIO) (TransportProgress, InputTurnOutcome, error) {
	if io.TerminateRequested() {
		return TransportProgress{}, shutdownInputTurn(io), nil
	}
	if err := io.PollControl(); err != nil {
		return TransportProgress{}, InputTurnOutcome{}, err
	}
	if io.TerminateRequested() {
		return TransportProgress{}, shutdownInputTurn(io), nil
	}
	progress, err := io.TickTransport()
	if err != nil {
		return progress, InputTurnOutcome{}, err
	}
	if err := io.PollObservation(); err != nil {
		return progress, InputTurnOutcome{}, err
	}
	if progress.OuterEOF {
		return progress, shutdownInputTurn(io), nil
	}
	if outcome, err := preemptInputWrites(io); err != nil || outcome.Shutdown != nil {
		return progress, outcome, err
	}
	outcome, err := turns.Turn(io)
	return progress, outcome, err
}

func (turns *InputTurns) Turn(io InputTurnIO) (InputTurnOutcome, error) {
	if err := turns.housekeep(io); err != nil {
		return InputTurnOutcome{}, err
	}
	terminating := io.TerminateRequested()
	io.TrackMessageEligibility(terminating)
	if terminating {
		return shutdownInputTurn(io), nil
	}
	state := io.State()
	previewDue := state.PreviewOccupied && state.DraftDue ||
		!state.PreviewOccupied && (state.InboxDue || state.DraftDue) && state.CanStagePreview
	if previewDue {
		if outcome, err := advanceTurnPreview(io); err != nil || outcome.Shutdown != nil {
			return outcome, err
		}
	}
	if state.InboxDue && state.AccountingPending {
		if io.TerminateRequested() {
			return shutdownInputTurn(io), nil
		}
		io.RetryPreviewAccounting()
	}
	state = io.State()
	if (turns.pending == nil || state.FinalizingDeferred) && turns.deferredDue(state, io.Now()) {
		if outcome, err := advanceTurnDeferred(io); err != nil || outcome.Shutdown != nil {
			return outcome, err
		}
	}
	if turns.pending != nil {
		return turns.advanceImmediate(io)
	}
	return InputTurnOutcome{}, nil
}

func (turns *InputTurns) housekeep(io InputTurnIO) error {
	now := io.Now()
	if now.Before(turns.housekeepingAt) {
		return nil
	}
	turns.housekeepingAt = now.Add(runnerHousekeepingPeriod)
	if err := io.HousekeepQueue(); err != nil {
		if io.DeferredFailed() {
			return err
		}
		io.RecordInputDiagnostic("queue_housekeeping", "queue housekeeping: "+err.Error())
	}
	return nil
}

func advanceTurnPreview(io InputTurnIO) (InputTurnOutcome, error) {
	deadline := io.Now().Add(runnerPreviewDrainBudget)
	drain, err := io.Quiesce(deadline)
	if isTransientTurnStorage(err) {
		io.InvalidatePreviewChat()
		return InputTurnOutcome{}, nil
	}
	if err != nil {
		return InputTurnOutcome{}, err
	}
	if outcome, err := preemptInputWrites(io); err != nil || outcome.Shutdown != nil {
		return outcome, err
	}
	if drain.Proof == nil || !io.Now().Before(deadline) || io.ResizeRequested() {
		io.InvalidatePreviewChat()
		return InputTurnOutcome{}, nil
	}
	err = io.AdvancePreview(drain.Proof, deadline)
	if isTransientTurnStorage(err) {
		io.InvalidatePreviewChat()
		return InputTurnOutcome{}, nil
	}
	return InputTurnOutcome{}, err
}

func (turns *InputTurns) deferredDue(state InputTurnState, now time.Time) bool {
	if !state.DeferredWork {
		return false
	}
	gate := inputTurnGate{state.Visibility, state.Eligibility}
	expired := state.DeferredDeadline != nil && !state.FinalizingDeferred && !now.Before(*state.DeferredDeadline)
	if !state.DeferredWriting && !expired && gate == turns.deferredGate && now.Before(turns.deferredAt) {
		return false
	}
	turns.deferredGate = gate
	turns.deferredAt = now.Add(runnerDeferredRetry)
	return true
}

func advanceTurnDeferred(io InputTurnIO) (InputTurnOutcome, error) {
	deadline := io.Now().Add(runnerDeferredBudget)
	proof, ready, err := deferredTurnProof(io, deadline)
	if err != nil || !ready {
		return InputTurnOutcome{}, deferredTurnError(io, err)
	}
	if outcome, err := preemptInputWrites(io); err != nil || outcome.Shutdown != nil {
		return outcome, err
	}
	if io.ResizeRequested() {
		return InputTurnOutcome{}, nil
	}
	_, err = io.AdvanceInput(proof, deadline)
	return InputTurnOutcome{}, deferredTurnError(io, err)
}

func deferredTurnProof(io InputTurnIO, deadline time.Time) (*DrainedInput, bool, error) {
	blocked, err := io.DeferredPreflight()
	if err != nil || blocked {
		return nil, false, err
	}
	state := io.State()
	if state.DeferredClosing {
		return nil, true, nil
	}
	until := tighterDrainDeadline(deadline, state.DeferredDrainDeadline)
	drain, err := io.Quiesce(until)
	if err != nil && !isTransientTurnStorage(err) {
		io.DeferredTransportFailed()
		return nil, false, err
	}
	if err == nil && drain.Proof != nil && io.Now().Before(until) {
		return drain.Proof, true, nil
	}
	if _, err := io.DeferredPreflight(); err != nil {
		return nil, false, err
	}
	return nil, io.State().DeferredClosing, nil
}

func deferredTurnError(io InputTurnIO, err error) error {
	if err == nil || io.DeferredFailed() {
		return err
	}
	io.RecordInputDiagnostic("deferred_input", "deferred input: "+err.Error())
	return nil
}

func (turns *InputTurns) advanceImmediate(io InputTurnIO) (InputTurnOutcome, error) {
	deadline := turns.pending.deadline
	state := io.State()
	if state.Reconciliation {
		reply, err := io.ContinueReconciliation(deadline)
		return turns.completeClient(reply, err), nil
	}
	until := tighterDrainDeadline(deadline, state.ComposerDrainDeadline)
	stageExpired := func() bool { return until.Before(deadline) && !io.Now().Before(until) }
	var proof *DrainedInput
	if !stageExpired() {
		drain, err := io.Quiesce(until)
		if !stageExpired() {
			if err != nil {
				reply, failure := io.PendingAttemptFailed(deadline, err)
				return turns.finishImmediate(io, reply, failure), nil
			}
			if drain.Proof == nil {
				return preemptInputWrites(io)
			}
			if io.Now().Before(deadline) {
				proof = drain.Proof
			}
		}
	}
	if outcome, err := preemptInputWrites(io); err != nil || outcome.Shutdown != nil {
		return outcome, err
	}
	if io.ResizeRequested() {
		return InputTurnOutcome{}, nil
	}
	reply, err := io.AdvanceInput(proof, deadline)
	return turns.finishImmediate(io, reply, err), nil
}

func (turns *InputTurns) finishImmediate(io InputTurnIO, reply *control.InputReply, err error) InputTurnOutcome {
	if reply == nil && err == nil {
		return InputTurnOutcome{}
	}
	io.FinishPendingAttempt()
	turns.deferredAt = time.Time{}
	return turns.completeClient(reply, err)
}

func (turns *InputTurns) completeClient(reply *control.InputReply, err error) InputTurnOutcome {
	if reply == nil && err == nil {
		return InputTurnOutcome{}
	}
	client := turns.pending
	turns.pending = nil
	if err != nil {
		return InputTurnOutcome{ClientID: client.id, ReplyError: err}
	}
	return InputTurnOutcome{ClientID: client.id, Reply: reply}
}

func shutdownInputTurn(io InputTurnIO) InputTurnOutcome {
	deadlines := io.ShutdownDeadlines()
	return InputTurnOutcome{Shutdown: &deadlines}
}

func preemptInputWrites(io InputTurnIO) (InputTurnOutcome, error) {
	if io.TerminateRequested() {
		return shutdownInputTurn(io), nil
	}
	deadlines, err := io.ObserveExit()
	return InputTurnOutcome{Shutdown: deadlines}, err
}

func tighterDrainDeadline(deadline time.Time, cutoff *time.Time) time.Time {
	if cutoff != nil && cutoff.Before(deadline) {
		return *cutoff
	}
	return deadline
}

func isTransientTurnStorage(err error) bool {
	return errors.Is(err, errTransportDeadline) || errors.Is(err, context.DeadlineExceeded) || errors.Is(err, os.ErrDeadlineExceeded) ||
		errors.Is(err, sqlite3.BUSY) || errors.Is(err, sqlite3.LOCKED) || errors.Is(err, sqlite3.IOERR) ||
		errors.Is(err, sqlite3.FULL) || errors.Is(err, sqlite3.CANTOPEN) || errors.Is(err, sqlite3.NOMEM) ||
		errors.Is(err, sqlite3.READONLY) || errors.Is(err, sqlite3.PROTOCOL)
}

func RunnerTickSleep(progress TransportProgress, nextObservation *time.Time, now time.Time) time.Duration {
	if progress.HumanBytes > 0 || progress.ForwardedBytes > 0 {
		return 0
	}
	if nextObservation == nil {
		return runnerIdleTickSleep
	}
	return max(0, min(runnerIdleTickSleep, nextObservation.Sub(now)))
}
