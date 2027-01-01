package lifecycle

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"time"
)

type ChildExitKind uint8

const (
	ChildExitCode ChildExitKind = iota
	ChildExitSignal
)

type ChildExit struct {
	Kind  ChildExitKind
	Value int32
}

type NativeExitCause struct {
	Kind       string `json:"kind"`
	ExitCode   *int32 `json:"exit_code"`
	ExitSignal *int32 `json:"exit_signal"`
}

func (exit ChildExit) Cause() NativeExitCause {
	switch exit.Kind {
	case ChildExitCode:
		return NativeExitCause{Kind: "native_exit", ExitCode: &exit.Value}
	case ChildExitSignal:
		return NativeExitCause{Kind: "native_exit", ExitSignal: &exit.Value}
	default:
		panic("unknown native exit kind")
	}
}

func (exit ChildExit) MarshalJSON() ([]byte, error) {
	switch exit.Kind {
	case ChildExitCode:
		return json.Marshal(struct{ Code int32 }{Code: exit.Value})
	case ChildExitSignal:
		return json.Marshal(struct{ Signal int32 }{Signal: exit.Value})
	default:
		return nil, errors.New("unknown native exit kind")
	}
}

func RunnerExitStatus(native *ChildExit, complete bool) (int32, error) {
	if native == nil {
		if complete {
			return 0, errors.New("complete cleanup requires actual native status")
		}
		return 1, nil
	}
	switch native.Kind {
	case ChildExitCode:
		if native.Value < 0 {
			return 0, errors.New("negative native exit code")
		}
		if native.Value == 0 && !complete {
			return 1, nil
		}
		return native.Value, nil
	case ChildExitSignal:
		if native.Value <= 0 {
			return 0, errors.New("positive native signal required")
		}
		if native.Value > math.MaxInt32-128 {
			return 0, errors.New("native exit signal overflow")
		}
		return 128 + native.Value, nil
	default:
		return 0, errors.New("unknown native exit kind")
	}
}

type ShutdownDeadlines struct {
	start time.Time
	unit  time.Duration
	limit *time.Time
}

func NewShutdownDeadlines(start time.Time, unit time.Duration) ShutdownDeadlines {
	if unit < 0 {
		panic("shutdown deadline unit must be nonnegative")
	}
	return ShutdownDeadlines{start: start, unit: unit}
}

func (deadlines ShutdownDeadlines) Clipped(limit time.Time) ShutdownDeadlines {
	if deadlines.limit == nil || limit.Before(*deadlines.limit) {
		deadlines.limit = &limit
	}
	return deadlines
}

func (deadlines ShutdownDeadlines) boundary(units int) time.Time {
	boundary := deadlines.start
	for range units {
		boundary = boundary.Add(deadlines.unit)
	}
	if deadlines.limit != nil && deadlines.limit.Before(boundary) {
		return *deadlines.limit
	}
	return boundary
}

func (deadlines ShutdownDeadlines) ChildDeadline() time.Time   { return deadlines.boundary(2) }
func (deadlines ShutdownDeadlines) DisplayDeadline() time.Time { return deadlines.boundary(3) }
func (deadlines ShutdownDeadlines) StorageDeadline() time.Time { return deadlines.boundary(4) }

type ShutdownOutcome struct {
	NativeExit   *ChildExit `json:"native_exit"`
	CleanupState string     `json:"cleanup_state"`
	Diagnostics  []string   `json:"diagnostics"`
}

func (outcome ShutdownOutcome) MarshalJSON() ([]byte, error) {
	type wireOutcome ShutdownOutcome
	if outcome.Diagnostics == nil {
		outcome.Diagnostics = []string{}
	}
	return json.Marshal(wireOutcome(outcome))
}

func NewShutdownOutcome(native *ChildExit, diagnostics []string) ShutdownOutcome {
	state := "complete"
	if len(diagnostics) != 0 {
		state = "incomplete"
	}
	return ShutdownOutcome{
		NativeExit: copyChildExit(native), CleanupState: state,
		Diagnostics: append([]string{}, diagnostics...),
	}
}

func copyChildExit(exit *ChildExit) *ChildExit {
	if exit == nil {
		return nil
	}
	value := *exit
	return &value
}

func (outcome *ShutdownOutcome) Fail(diagnostic string) {
	outcome.Diagnostics = append(outcome.Diagnostics, diagnostic)
	outcome.CleanupState = "incomplete"
}

func (outcome *ShutdownOutcome) noteError(err error) {
	if err != nil {
		outcome.Fail(err.Error())
	}
}

func (outcome *ShutdownOutcome) reconcileExit(exit *ChildExit, err error, conflict string) {
	if err != nil {
		outcome.Fail(err.Error())
		return
	}
	if exit == nil {
		return
	}
	if outcome.NativeExit == nil {
		outcome.NativeExit = copyChildExit(exit)
	} else if *outcome.NativeExit != *exit {
		outcome.Fail(conflict)
	}
}

type ShutdownHost interface {
	Now() time.Time
	GateProgrammaticInput()
	TermVerifiedDescendants() error
	DrainAndReapUntil(deadline time.Time) (*ChildExit, error)
	KillVerifiedSurvivors() error
	ClosePTY() error
	FinalNativeExit() (*ChildExit, error)
	NativeWasSpawned() bool
	FlushDisplayUntil(deadline time.Time) (uint64, error)
	FinishEventsUntil(deadline time.Time, native *ChildExit) (pending, unsavedGap uint64, err error)
	RestoreTerminal() error
}

func Shutdown(host ShutdownHost, deadlines ShutdownDeadlines, native *ChildExit) ShutdownOutcome {
	outcome := NewShutdownOutcome(native, nil)
	host.GateProgrammaticInput()
	outcome.noteError(host.TermVerifiedDescendants())
	drained, err := host.DrainAndReapUntil(deadlines.ChildDeadline())
	outcome.reconcileExit(drained, err, "conflicting native exit status")
	outcome.noteError(host.KillVerifiedSurvivors())
	outcome.noteError(host.ClosePTY())
	dropped, displayErr := host.FlushDisplayUntil(deadlines.DisplayDeadline())
	outcome.noteError(displayErr)
	final, err := host.FinalNativeExit()
	outcome.reconcileExit(final, err, "conflicting final native exit status")
	storageDeadline := deadlines.StorageDeadline()
	pending, gap, storageErr := host.FinishEventsUntil(storageDeadline, copyChildExit(outcome.NativeExit))
	outcome.noteError(storageErr)
	outcome.noteError(host.RestoreTerminal())
	if host.Now().After(storageDeadline) {
		outcome.Fail("shutdown exceeded its original storage deadline")
	}
	if displayErr == nil && dropped > 0 {
		outcome.Fail(fmt.Sprintf("display truncated: %d undelivered bytes", dropped))
	}
	if storageErr == nil && (pending > 0 || gap > 0) {
		outcome.Fail(fmt.Sprintf("pending events=%d unsaved observation gap=%d", pending, gap))
	}
	if outcome.NativeExit == nil && host.NativeWasSpawned() {
		outcome.Fail("native exit remains unconfirmed")
	}
	return outcome
}
