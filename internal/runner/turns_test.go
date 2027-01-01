package runner

import (
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/ncruces/go-sqlite3"
)

func TestInputTurnsPumpNativeInputWhileDisplayAndControlAreBlocked(t *testing.T) {
	turns := NewInputTurns()
	f := turnsTestNew(t, TransportLimits{InputBytes: 16, DisplayBytes: 4, BytesPerTick: 8})
	f.controlBlocked, f.terminal.display.blocked = true, true
	f.housekeepErr = sqlite3.BUSY
	f.terminal.outer.queue("key")
	f.terminal.native.input.queue("abcde")
	deadline := f.Now().Add(time.Second)
	turnsTestAdmit(t, turns, 77, deadline)
	if err := turns.AdmitClient(78, deadline.Add(time.Second)); err == nil {
		t.Fatal("overlapping immediate attempt replaced the admitted client")
	}

	f.advance = func(proof *DrainedInput, got time.Time) (*control.InputReply, error) {
		if f.controlBlocked || f.terminal.display.blocked || !got.Equal(deadline) {
			t.Fatalf("immediate attempt crossed a blocked transport or changed deadline: %v", got)
		}
		if err := f.terminal.transport.ConsumeInputProof(proof, got); err != nil {
			t.Fatalf("resumed write had no current proof: %v", err)
		}
		if _, err := f.terminal.native.Write([]byte("!")); err != nil {
			t.Fatal(err)
		}
		return turnsTestReply(), nil
	}
	progress, outcome, err := turns.RunTurn(f)
	turnsTestContinue(t, outcome, err)
	if progress.ForwardedBytes != 3 || f.terminal.native.output.bytes != "key" ||
		f.terminal.native.input.consumed != "abcd" || f.terminal.display.bytes != "" ||
		!slices.Equal(f.trace, []string{"control", "transport", "observe", "housekeep", "track", "drain"}) {
		t.Fatalf("first blocked turn progress=%+v native=%q output consumed=%q display=%q trace=%v",
			progress, f.terminal.native.output.bytes, f.terminal.native.input.consumed, f.terminal.display.bytes, f.trace)
	}
	if len(f.diagnostics) != 1 || !strings.HasPrefix(f.diagnostics[0], "queue_housekeeping: ") {
		t.Fatalf("housekeeping diagnostics = %q; want one nonfatal storage diagnostic", f.diagnostics)
	}

	f.trace = nil
	f.terminal.outer.queue("more")
	progress, outcome, err = turns.RunTurn(f)
	turnsTestContinue(t, outcome, err)
	if progress.ForwardedBytes != 4 || f.terminal.native.output.bytes != "keymore" ||
		f.terminal.native.input.consumed != "abcd" ||
		!slices.Equal(f.trace, []string{"control", "transport", "observe", "track", "drain"}) {
		t.Fatalf("second blocked turn progress=%+v native=%q output consumed=%q trace=%v",
			progress, f.terminal.native.output.bytes, f.terminal.native.input.consumed, f.trace)
	}

	f.controlBlocked, f.terminal.display.blocked = false, false
	_, outcome, err = turns.RunTurn(f)
	turnsTestCheckReply(t, outcome, err, 77)
	if f.terminal.native.output.bytes != "keymore!" || f.terminal.display.bytes != "abcde" ||
		f.terminal.transport.Snapshot().Screen.Contents != "abcde" || f.blockedPolls != 2 {
		t.Fatalf("resumed turn: native=%q display=%q screen=%q blocked polls=%d",
			f.terminal.native.output.bytes, f.terminal.display.bytes, f.terminal.transport.Snapshot().Screen.Contents, f.blockedPolls)
	}
	_, outcome, err = turns.RunTurn(f)
	turnsTestContinue(t, outcome, err)
	if f.terminal.native.output.bytes != "keymore!" {
		t.Fatalf("completed request wrote again: %q", f.terminal.native.output.bytes)
	}
}

func TestInputTurnsPreviewPressureDoesNotStarveAccountingOrImmediateClient(t *testing.T) {
	turns := NewInputTurns()
	f := turnsTestNew(t, transportTestLimits())
	f.state.InboxDue, f.state.CanStagePreview, f.state.AccountingPending = true, true, true
	admitted := f.Now().Add(time.Second)
	turnsTestAdmit(t, turns, 19, admitted)
	f.quiesce = func(deadline time.Time) (InputDrain, error) {
		if !slices.Contains(f.trace, "invalidate-preview") {
			if want := f.Now().Add(200 * time.Millisecond); !deadline.Equal(want) {
				t.Fatalf("preview deadline = %v; want independent budget %v", deadline, want)
			}
			return InputDrain{}, sqlite3.BUSY
		}
		if !deadline.Equal(admitted) {
			t.Fatalf("immediate drain deadline = %v; want original %v", deadline, admitted)
		}
		return f.drain(deadline)
	}
	f.advance = func(proof *DrainedInput, deadline time.Time) (*control.InputReply, error) {
		if proof == nil || !deadline.Equal(admitted) {
			t.Fatalf("immediate advance = proof %+v deadline %v", proof, deadline)
		}
		return turnsTestReply(), nil
	}
	outcome, err := turns.Turn(f)
	turnsTestCheckReply(t, outcome, err, 19)
	want := []string{"housekeep", "track", "drain", "invalidate-preview", "accounting", "drain", "input", "finish"}
	if !slices.Equal(f.trace, want) {
		t.Fatalf("contended preview order=%v; want %v", f.trace, want)
	}
}

func TestInputTurnsContinuesOccupiedPreviewBeforeDeferredAndUsesClientPriority(t *testing.T) {
	for _, tc := range []struct {
		name       string
		immediate  bool
		finalizing bool
		want       []string
	}{
		{"occupied preview then queued work", false, false, []string{"housekeep", "track", "drain", "preview", "preflight", "drain", "input"}},
		{"immediate client before deferred queue", true, false, []string{"housekeep", "track", "drain", "preview", "drain", "input", "finish"}},
		{"finalizing deferred before immediate client", true, true,
			[]string{"housekeep", "track", "drain", "preview", "preflight", "drain", "input", "drain", "input", "finish"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			turns := NewInputTurns()
			f := turnsTestNew(t, transportTestLimits())
			f.state.PreviewOccupied, f.state.DraftDue, f.state.DeferredWork = true, true, true
			f.state.FinalizingDeferred = tc.finalizing
			admitted := f.Now().Add(750 * time.Millisecond)
			if tc.immediate {
				turnsTestAdmit(t, turns, 9, admitted)
			}
			f.preview = func(proof *DrainedInput, deadline time.Time) error {
				if proof == nil || !deadline.Equal(f.Now().Add(200*time.Millisecond)) {
					t.Fatalf("occupied preview = proof %+v deadline %v", proof, deadline)
				}
				f.state.PreviewOccupied = false
				return nil
			}
			f.advance = func(proof *DrainedInput, deadline time.Time) (*control.InputReply, error) {
				if proof == nil || f.state.PreviewOccupied {
					t.Fatalf("input ran before preview settled or without transport proof: %+v", proof)
				}
				if deadline.Equal(admitted) {
					return turnsTestReply(), nil
				}
				if !deadline.Equal(f.Now().Add(5 * time.Second)) {
					t.Fatalf("deferred deadline=%v; want five-second attempt", deadline)
				}
				return nil, nil
			}
			outcome, err := turns.Turn(f)
			if tc.immediate {
				turnsTestCheckReply(t, outcome, err, 9)
			} else {
				turnsTestContinue(t, outcome, err)
			}
			if !slices.Equal(f.trace, tc.want) {
				t.Fatalf("input work order=%v; want %v", f.trace, tc.want)
			}
		})
	}
}

func TestInputTurnsPacesRetriesAndWakesForGateChangeOrActiveWrite(t *testing.T) {
	turns := NewInputTurns()
	f := turnsTestNew(t, transportTestLimits())
	f.state.DeferredWork = true
	f.state.Eligibility = "hold:candidate"
	f.preflightBlocked = true
	start := f.Now()
	for _, tc := range []struct {
		name      string
		at        time.Duration
		mutate    func()
		preflight bool
		housekeep bool
	}{
		{name: "first turn", at: 0, preflight: true, housekeep: true},
		{name: "not due", at: 99 * time.Millisecond},
		{name: "retry due", at: 100 * time.Millisecond, preflight: true},
		{name: "gate changed", at: 101 * time.Millisecond, mutate: func() { f.state.Eligibility = "composer_empty" }, preflight: true},
		{name: "actively writing", at: 102 * time.Millisecond, mutate: func() { f.state.DeferredWriting = true }, preflight: true},
		{name: "another gate change", at: 999 * time.Millisecond, mutate: func() {
			f.state.DeferredWriting = false
			f.state.Visibility = "visible"
		}, preflight: true},
		{name: "housekeeping due independently", at: time.Second, housekeep: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f.terminal.now = start.Add(tc.at)
			f.trace = nil
			if tc.mutate != nil {
				tc.mutate()
			}
			outcome, err := turns.Turn(f)
			turnsTestContinue(t, outcome, err)
			want := []string{"track"}
			if tc.housekeep {
				want = append([]string{"housekeep"}, want...)
			}
			if tc.preflight {
				want = append(want, "preflight")
			}
			if !slices.Equal(f.trace, want) {
				t.Fatalf("paced turn trace=%v; want %v", f.trace, want)
			}
		})
	}
}

func TestInputTurnsDeferredClosingDoesNotWaitForOrdinaryDrain(t *testing.T) {
	turns := NewInputTurns()
	f := turnsTestNew(t, transportTestLimits())
	f.state.DeferredWork, f.state.DeferredClosing = true, true
	f.quiesce = func(time.Time) (InputDrain, error) {
		t.Fatal("deferred closing waited for an ordinary drain")
		return InputDrain{}, errors.New("unexpected drain")
	}
	f.advance = func(proof *DrainedInput, deadline time.Time) (*control.InputReply, error) {
		if proof != nil || !deadline.Equal(f.Now().Add(5*time.Second)) {
			t.Fatalf("deferred closing = proof %+v deadline %v; want closing budget and no ordinary proof", proof, deadline)
		}
		return nil, nil
	}
	outcome, err := turns.Turn(f)
	turnsTestContinue(t, outcome, err)
	if want := []string{"housekeep", "track", "preflight", "input"}; !slices.Equal(f.trace, want) {
		t.Fatalf("deferred closing order=%v; want %v", f.trace, want)
	}
}

func TestInputTurnsComposerCutoffDiscardsExpiredProofWithoutRenewingClient(t *testing.T) {
	turns := NewInputTurns()
	f := turnsTestNew(t, transportTestLimits())
	admitted := f.Now().Add(time.Second)
	cutoff := f.Now().Add(100 * time.Millisecond)
	f.state.ComposerDrainDeadline = &cutoff
	turnsTestAdmit(t, turns, 54, admitted)
	f.quiesce = func(deadline time.Time) (InputDrain, error) {
		if !deadline.Equal(cutoff) {
			t.Fatalf("composer drain deadline = %v; want cutoff %v", deadline, cutoff)
		}
		drain, err := f.drain(deadline)
		if err != nil || drain.Proof == nil {
			t.Fatalf("fixture could not observe quiescence: %+v, %v", drain, err)
		}
		f.terminal.now = cutoff
		return drain, nil
	}
	f.advance = func(proof *DrainedInput, deadline time.Time) (*control.InputReply, error) {
		if proof != nil || !deadline.Equal(admitted) {
			t.Fatalf("expired composer proof=%+v, deadline=%v; want no proof and original deadline %v", proof, deadline, admitted)
		}
		return turnsTestReply(), nil
	}
	outcome, err := turns.Turn(f)
	turnsTestCheckReply(t, outcome, err, 54)
	f.trace = nil
	outcome, err = turns.Turn(f)
	turnsTestContinue(t, outcome, err)
	if slices.Contains(f.trace, "input") {
		t.Fatalf("completed request repeated work: %v", f.trace)
	}
}

func TestInputTurnsPreemptsWritesAfterDrainForExitTerminationAndResize(t *testing.T) {
	for _, name := range []string{"termination", "native exit", "resize"} {
		t.Run(name, func(t *testing.T) {
			turns := NewInputTurns()
			f := turnsTestNew(t, transportTestLimits())
			deadline := f.Now().Add(time.Second)
			turnsTestAdmit(t, turns, 82, deadline)
			f.quiesce = func(until time.Time) (InputDrain, error) {
				result, err := f.drain(until)
				switch name {
				case "termination":
					f.terminate = true
				case "native exit":
					shutdown := f.ShutdownDeadlines()
					f.exited = &shutdown
				case "resize":
					f.resize = true
				}
				return result, err
			}
			outcome, err := turns.Turn(f)
			if err != nil || slices.Contains(f.trace, "input") || outcome.Reply != nil || outcome.ReplyError != nil {
				t.Fatalf("staged %s turn outcome=%+v, error=%v trace=%v", name, outcome, err, f.trace)
			}
			if name != "resize" {
				if outcome.Shutdown == nil || !outcome.Shutdown.StorageDeadline().Equal(f.ShutdownDeadlines().StorageDeadline()) {
					t.Fatalf("%s did not start the prescribed shutdown: %+v", name, outcome)
				}
				return
			}
			turnsTestContinue(t, outcome, nil)
			f.resize, f.quiesce = false, nil
			f.advance = func(proof *DrainedInput, got time.Time) (*control.InputReply, error) {
				if proof == nil || !got.Equal(deadline) {
					t.Fatalf("resize retry received proof %+v and deadline %v", proof, got)
				}
				return turnsTestReply(), nil
			}
			outcome, err = turns.Turn(f)
			turnsTestCheckReply(t, outcome, err, 82)
		})
	}
}

func TestInputTurnsReconciliationCompletesClientWithoutPaneIO(t *testing.T) {
	turns := NewInputTurns()
	f := turnsTestNew(t, transportTestLimits())
	f.state.Reconciliation = true
	admitted := f.Now().Add(time.Second)
	turnsTestAdmit(t, turns, 63, admitted)
	cause := errors.New("writer rejected the first delivery result")
	f.reconcile = func(deadline time.Time) (*control.InputReply, error) {
		if !deadline.Equal(admitted) {
			t.Fatalf("reconciliation deadline = %v; want %v", deadline, admitted)
		}
		return nil, cause
	}
	outcome, err := turns.Turn(f)
	if err != nil || outcome.ClientID != 63 || !errors.Is(outcome.ReplyError, cause) ||
		outcome.Reply != nil || outcome.Shutdown != nil ||
		slices.Contains(f.trace, "drain") || slices.Contains(f.trace, "input") {
		t.Fatalf("reconciliation outcome=%+v error=%v trace=%v", outcome, err, f.trace)
	}
	f.trace = nil
	outcome, err = turns.Turn(f)
	turnsTestContinue(t, outcome, err)
	if slices.Contains(f.trace, "reconcile") {
		t.Fatalf("completed reconciliation repeated: %v", f.trace)
	}
}

func TestRunnerTickSleepSkipsIdleWaitWhenOuterInputMoves(t *testing.T) {
	now := time.Unix(100, 0)
	before := now.Add(-time.Millisecond)
	early := now.Add(500 * time.Microsecond)
	later := now.Add(time.Second)
	for _, tc := range []struct {
		name     string
		progress TransportProgress
		next     *time.Time
		want     time.Duration
	}{
		{"outer read", TransportProgress{HumanBytes: 1}, &later, 0},
		{"queued input written", TransportProgress{ForwardedBytes: 1}, &later, 0},
		{"idle", TransportProgress{}, nil, 2 * time.Millisecond},
		{"observation before idle boundary", TransportProgress{}, &early, 500 * time.Microsecond},
		{"observation already due", TransportProgress{}, &before, 0},
		{"observation after idle boundary", TransportProgress{}, &later, 2 * time.Millisecond},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := RunnerTickSleep(tc.progress, tc.next, now); got != tc.want {
				t.Fatalf("runner idle sleep=%s; want %s", got, tc.want)
			}
		})
	}
}

type turnsTestIO struct {
	t                *testing.T
	terminal         *transportTestFixture
	state            InputTurnState
	trace            []string
	diagnostics      []string
	housekeepErr     error
	controlBlocked   bool
	blockedPolls     int
	preflightBlocked bool
	terminate        bool
	resize           bool
	exited           *lifecycle.ShutdownDeadlines
	quiesce          func(time.Time) (InputDrain, error)
	advance          func(*DrainedInput, time.Time) (*control.InputReply, error)
	preview          func(*DrainedInput, time.Time) error
	reconcile        func(time.Time) (*control.InputReply, error)
}

func turnsTestNew(t *testing.T, limits TransportLimits) *turnsTestIO {
	t.Helper()
	return &turnsTestIO{t: t, terminal: transportTestNew(t, limits)}
}

func (f *turnsTestIO) Now() time.Time        { return f.terminal.now }
func (f *turnsTestIO) State() InputTurnState { return f.state }

func (f *turnsTestIO) PollControl() error {
	f.trace = append(f.trace, "control")
	if f.controlBlocked {
		f.blockedPolls++
	}
	return nil
}

func (f *turnsTestIO) TickTransport() (TransportProgress, error) {
	f.trace = append(f.trace, "transport")
	return f.terminal.transport.Tick(&f.terminal.outer, &f.terminal.native, &f.terminal.display, &f.terminal.observer)
}

func (f *turnsTestIO) PollObservation() error {
	f.trace = append(f.trace, "observe")
	return nil
}

func (f *turnsTestIO) HousekeepQueue() error {
	f.trace = append(f.trace, "housekeep")
	return f.housekeepErr
}

func (f *turnsTestIO) TrackMessageEligibility(bool) { f.trace = append(f.trace, "track") }

func (f *turnsTestIO) drain(deadline time.Time) (InputDrain, error) {
	return f.terminal.transport.QuiesceForInput(&f.terminal.outer, &f.terminal.native, &f.terminal.display, &f.terminal.observer, deadline)
}

func (f *turnsTestIO) Quiesce(deadline time.Time) (InputDrain, error) {
	f.trace = append(f.trace, "drain")
	if f.quiesce != nil {
		return f.quiesce(deadline)
	}
	return f.drain(deadline)
}

func (f *turnsTestIO) AdvanceInput(proof *DrainedInput, deadline time.Time) (*control.InputReply, error) {
	f.trace = append(f.trace, "input")
	if f.advance == nil {
		f.t.Fatal("unexpected input advancement")
	}
	return f.advance(proof, deadline)
}

func (f *turnsTestIO) AdvancePreview(proof *DrainedInput, deadline time.Time) error {
	f.trace = append(f.trace, "preview")
	if f.preview == nil {
		f.t.Fatal("unexpected preview advancement")
	}
	return f.preview(proof, deadline)
}

func (f *turnsTestIO) RetryPreviewAccounting() { f.trace = append(f.trace, "accounting") }
func (f *turnsTestIO) InvalidatePreviewChat()  { f.trace = append(f.trace, "invalidate-preview") }

func (f *turnsTestIO) DeferredPreflight() (bool, error) {
	f.trace = append(f.trace, "preflight")
	return f.preflightBlocked, nil
}

func (f *turnsTestIO) DeferredTransportFailed() { f.trace = append(f.trace, "deferred-failed") }

func (f *turnsTestIO) PendingAttemptFailed(_ time.Time, cause error) (*control.InputReply, error) {
	f.trace = append(f.trace, "pending-failed")
	return nil, cause
}

func (f *turnsTestIO) ContinueReconciliation(deadline time.Time) (*control.InputReply, error) {
	f.trace = append(f.trace, "reconcile")
	if f.reconcile == nil {
		f.t.Fatal("unexpected reconciliation")
	}
	return f.reconcile(deadline)
}

func (f *turnsTestIO) FinishPendingAttempt() { f.trace = append(f.trace, "finish") }

func (f *turnsTestIO) RecordInputDiagnostic(source, detail string) {
	f.diagnostics = append(f.diagnostics, source+": "+detail)
}

func (f *turnsTestIO) DeferredFailed() bool     { return false }
func (f *turnsTestIO) TerminateRequested() bool { return f.terminate }
func (f *turnsTestIO) ResizeRequested() bool    { return f.resize }

func (f *turnsTestIO) ShutdownDeadlines() lifecycle.ShutdownDeadlines {
	return lifecycle.NewShutdownDeadlines(f.Now(), time.Second)
}

func (f *turnsTestIO) ObserveExit() (*lifecycle.ShutdownDeadlines, error) { return f.exited, nil }

func turnsTestAdmit(t *testing.T, turns *InputTurns, client uint64, deadline time.Time) {
	t.Helper()
	if err := turns.AdmitClient(client, deadline); err != nil {
		t.Fatal(err)
	}
}

func turnsTestContinue(t *testing.T, got InputTurnOutcome, err error) {
	t.Helper()
	if err != nil || got.Shutdown != nil || got.Reply != nil || got.ReplyError != nil {
		t.Fatalf("runner outcome=%+v, error=%v; want another turn without a reply", got, err)
	}
}

func turnsTestCheckReply(t *testing.T, got InputTurnOutcome, err error, client uint64) {
	t.Helper()
	if err != nil || got.Shutdown != nil || got.ReplyError != nil || got.ClientID != client ||
		got.Reply == nil || got.Reply.Submission == nil || got.Reply.Submission.Status != "rejected" {
		t.Fatalf("runner outcome=%+v, error=%v; want reply for client %d", got, err, client)
	}
}

func turnsTestReply() *control.InputReply {
	return &control.InputReply{Submission: &control.InputSubmission{
		Status: "rejected", Stage: "zero_bytes", Reason: new("fixture refusal"),
	}}
}
