package lifecycle

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/ncruces/go-sqlite3"
)

func TestWrappedInputFindsDurableHistoryBeforeTouchingPane(t *testing.T) {
	fixture := newInputClientTestFixture(t)
	request := inputClientTestRequest("retained")
	row := fixture.reserve(t, request, "")
	host := fixture.host(t)
	identity := artifact.ControlIdentityFromRun(fixture.run)
	stored, err := FindSubmission(fixture.conn, identity, request, fixture.deadline, host.Now)
	if err != nil || stored == nil || stored.InputID != row.InputID || stored.State != "in_progress" {
		t.Fatalf("durable lookup = %+v, %v; want input %d in progress", stored, err, row.InputID)
	}
	got, err := fixture.submit(request, host)
	if err != nil || got.Status != "uncertain" || got.Stage != "unknown" || got.InputID == nil || *got.InputID != row.InputID ||
		got.OutputSeq != nil || got.Delivery == nil || got.Delivery.Status != "uncertain" {
		t.Fatalf("historical submission = %+v, %v", got, err)
	}
	conflict := request
	conflict.Literal = "different private text"
	_, err = fixture.submit(conflict, host)
	assertInputClientFailure(t, err, "conflicting input operation key reuse", fixture.run.RunID, row.InputID, request.OperationKey)
	if strings.Contains(err.Error(), conflict.Literal) {
		t.Fatal("collision diagnostic exposed the literal")
	}
	fixture.deadline = host.now
	_, err = fixture.submit(request, host)
	assertInputClientFailure(t, err, "operation exceeded its deadline", fixture.run.RunID, 0, request.OperationKey)
	if len(host.calls) != 0 {
		t.Fatalf("durable and expired requests touched the host: %v", host.calls)
	}
}

func TestWrappedInputUsesReceiptCommittedDuringLockAcquisition(t *testing.T) {
	fixture := newInputClientTestFixture(t)
	request := inputClientTestRequest("wins-lock-race")
	row := fixture.reserve(t, request, "")
	if _, err := broker.RecordInputState(fixture.observer, fixture.run.Owner(), row.InputID, "in_progress", "ready"); err != nil {
		t.Fatal(err)
	}
	host := fixture.host(t)
	host.onLock = func() {
		pendingExec(t, fixture.observer, "UPDATE member_input_operations SET state='accepted', delivery_method='profile'")
	}
	got, err := fixture.submit(request, host)
	if err != nil || got.Status != "accepted" || got.InputID == nil || *got.InputID != row.InputID || got.OutputSeq != nil {
		t.Fatalf("receipt that won during lock acquire = %+v, %v", got, err)
	}
	if !slices.Equal(host.calls, []string{"sample", "lock", "close"}) {
		t.Fatalf("winning receipt went through live stages: %v", host.calls)
	}
}

func TestWrappedInputPersistsHealthBeforeOneExchangeAndReplaysLostReply(t *testing.T) {
	for _, loseReply := range []bool{false, true} {
		name := "accepted while runner still owns lock"
		if loseReply {
			name = "lost reply after durable reservation"
		}
		t.Run(name, func(t *testing.T) {
			fixture := newInputClientTestFixture(t)
			request := inputClientTestRequest("only-exchange")
			host := fixture.host(t)
			host.onLock = func() { host.now = host.now.Add(20 * time.Millisecond) }
			host.onHealth = func() {}
			var row broker.InputOperation
			host.onExchange = func(wire control.InputRequest) (control.InputReply, error) {
				host.assertWire(t, wire, request)
				run, err := broker.GetRun(fixture.observer, fixture.run.RunID)
				if err != nil || run.LastHealthAt == nil || *run.LastHealthAt != host.WallStamp() {
					t.Fatalf("runner saw no committed health renewal: %+v, %v", run.LastHealthAt, err)
				}
				fixture.assertNoReceipt(t, request)
				row = fixture.reserve(t, request, "")
				if loseReply {
					return control.InputReply{}, errors.New("runner reply lost")
				}
				row, err = broker.RecordInputState(fixture.observer, fixture.run.Owner(), row.InputID, "in_progress", "accepted")
				if err != nil {
					t.Fatal(err)
				}
				return inputClientTestReply(row, "accepted", "submitted", nil), nil
			}
			got, err := fixture.submit(request, host)
			wantStatus := "accepted"
			if loseReply {
				wantStatus = "uncertain"
				assertInputClientFailure(t, err, "runner reply lost", fixture.run.RunID, 0, request.OperationKey)
			} else if err != nil || got.Status != "accepted" || got.InputID == nil || *got.InputID != row.InputID {
				t.Fatalf("accepted reply = %+v, %v", got, err)
			}
			if len(host.requests) != 1 || host.held {
				t.Fatalf("first submission effects: %v, held=%t, requests=%d", host.calls, host.held, len(host.requests))
			}
			replay := fixture.host(t)
			replayed, err := fixture.submit(request, replay)
			if err != nil || replayed.Status != wantStatus || replayed.InputID == nil || *replayed.InputID != row.InputID || len(replay.calls) != 0 {
				t.Fatalf("replay = %+v, %v; host calls %v", replayed, err, replay.calls)
			}
		})
	}
}

func TestWrappedInputRevalidatesPlacementAfterLockAndHealth(t *testing.T) {
	for _, phase := range []string{"lock", "health"} {
		t.Run(phase, func(t *testing.T) {
			fixture := newInputClientTestFixture(t)
			request := inputClientTestRequest("placement-changed")
			host := fixture.host(t)
			drift := func() {
				pendingExec(t, fixture.observer, `UPDATE member_placements SET mux_session='moved' WHERE mux_pane_id='%2'`)
			}
			host.onLock = func() {}
			if phase == "lock" {
				host.onLock = drift
			} else {
				host.onHealth = drift
			}
			_, err := fixture.submit(request, host)
			assertInputClientFailure(t, err, "submission member placement changed", fixture.run.RunID, 0, request.OperationKey)
			fixture.assertNoReceipt(t, request)
			if len(host.requests) != 0 || host.held {
				t.Fatalf("moved target reached exchange or retained a lock: %v", host.calls)
			}
			recorded, err := broker.GetRun(fixture.observer, fixture.run.RunID)
			if err != nil || recorded.LastHealthAt == nil || *recorded.LastHealthAt != *fixture.run.LastHealthAt {
				t.Fatalf("moved target changed persisted health: %+v, %v", recorded.LastHealthAt, err)
			}
		})
	}
}

func TestWrappedInputRetainsQueuedAcknowledgmentAfterDurableDispatchAdvances(t *testing.T) {
	fixture := newInputClientTestFixture(t)
	request := inputClientTestRequest("queued-ack")
	host := fixture.host(t)
	host.onLock, host.onHealth = func() {}, func() {}
	var inputID int64
	host.onExchange = func(wire control.InputRequest) (control.InputReply, error) {
		host.assertWire(t, wire, request)
		queued := fixture.reserve(t, request, "composer_busy")
		inputID = queued.InputID
		if _, err := (broker.DeferredChange{Kind: broker.DeferredBegin}).Apply(fixture.observer, fixture.run.Owner(), queued); err != nil {
			t.Fatal(err)
		}
		if _, err := broker.RecordInputState(fixture.observer, fixture.run.Owner(), inputID, "in_progress", "accepted"); err != nil {
			t.Fatal(err)
		}
		return inputClientTestReply(queued, "queued", "zero_bytes", new("composer_busy")), nil
	}
	queued, err := fixture.submit(request, host)
	if err != nil || queued.Status != "queued" || queued.Stage != "zero_bytes" || queued.InputID == nil || *queued.InputID != inputID ||
		queued.Reason == nil || *queued.Reason != "composer_busy" || queued.Delivery == nil || queued.Delivery.Status != "queued" {
		t.Fatalf("queue acknowledgment after dispatch = %+v, %v", queued, err)
	}
	replay := fixture.host(t)
	accepted, err := fixture.submit(request, replay)
	if err != nil || accepted.Status != "accepted" || accepted.InputID == nil || *accepted.InputID != inputID || len(replay.calls) != 0 {
		t.Fatalf("replay of dispatched receipt = %+v, %v; host calls %v", accepted, err, replay.calls)
	}
}

func TestWrappedInputRejectsReplyContradictionsAndRetainsExplicitSelectorForBusyHint(t *testing.T) {
	for _, mode := range []string{"input ID mismatch", "durable state contradiction", "busy after rejected reply"} {
		t.Run(mode, func(t *testing.T) {
			fixture := newInputClientTestFixture(t)
			request := inputClientTestRequest("invalid-result")
			alias := filepath.Join(filepath.Dir(fixture.path), "O'Brien team.db")
			if err := os.Symlink(fixture.path, alias); err != nil {
				t.Fatal(err)
			}
			selector := "sqlite:///" + alias
			fixture.settings = InputSettings{DatabaseURL: selector, ExplicitDatabaseURL: &selector}
			host := fixture.host(t)
			host.onLock, host.onHealth = func() {}, func() {}
			host.reacquire = mode != "busy after rejected reply"
			var row broker.InputOperation
			host.onExchange = func(wire control.InputRequest) (control.InputReply, error) {
				host.assertWire(t, wire, request)
				row = fixture.reserve(t, request, "")
				reply := inputClientTestReply(row, "accepted", "submitted", nil)
				switch mode {
				case "input ID mismatch":
					reply.Submission.InputID = new(row.InputID + 1)
				case "busy after rejected reply":
					reply = inputClientTestReply(row, "rejected", "zero_bytes", new("fixture rejection"))
				}
				return reply, nil
			}
			_, err := fixture.submit(request, host)
			want := "submission reply input identity mismatch"
			switch mode {
			case "durable state contradiction":
				want = "submission reply contradicts durable state"
			case "busy after rejected reply":
				want = "pane input lock remained busy after the runner reported rejected; inspect the result with cafleet input show " +
					strconv.FormatInt(row.InputID, 10) + " --json --database-url '" +
					strings.ReplaceAll(selector, "'", `'\''`) + "'"
			}
			assertInputClientFailure(t, err, want, fixture.run.RunID, row.InputID, request.OperationKey)
			if len(host.requests) != 1 || host.held {
				t.Fatalf("refusal lost ownership or retried input: %v", host.calls)
			}
			persisted, err := broker.GetInput(fixture.observer, row.InputID)
			if err != nil || persisted.State != "in_progress" {
				t.Fatalf("ambiguous receipt was rewritten: %+v, %v", persisted, err)
			}
		})
	}
}

type inputClientTestFixture struct {
	conn, observer  *sqlite3.Conn
	path            string
	settings        InputSettings
	run             broker.RunRecord
	placement       broker.Placement
	start, deadline time.Time
}

func newInputClientTestFixture(t *testing.T) inputClientTestFixture {
	t.Helper()
	conn, path, spec, settings := pendingFixture(t)
	registered, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if err != nil || registered == nil {
		t.Fatalf("register input client fixture = %+v, %v", registered, err)
	}
	if _, err := artifact.CreateRunArtifacts(conn, registered.Run.RunID, time.Now().Add(5*time.Second)); err != nil {
		t.Fatal(err)
	}
	pendingExec(t, conn, `UPDATE member_placements SET mux_pane_id='%2', mux_window_id='@2', mux_window_name='cafleet-1-5' WHERE mux_pane_id IS NULL`)
	pendingExec(t, conn, `UPDATE member_runs SET status='running', owner_epoch=2, owner_kind='runner', owner_pid=401, owner_start_identity='runner-start',
		runner_pid=401, runner_start_identity='runner-start', child_pid=402, child_start_identity='child-start',
		started_at='2026-01-01T00:00:00Z', last_health_at='2026-01-01T00:00:00Z'`)
	run, err := broker.GetRun(conn, registered.Run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	member, err := broker.GetMember(conn, run.MemberID, run.FleetID)
	if err != nil || member == nil {
		t.Fatalf("input fixture member = %+v, %v", member, err)
	}
	start := time.Now()
	return inputClientTestFixture{conn: conn, observer: pendingOpen(t, path), path: path,
		settings: InputSettings{DatabaseURL: "sqlite:///" + path}, run: run, placement: member.Placement,
		start: start, deadline: start.Add(2 * time.Second)}
}

func (fixture inputClientTestFixture) host(t *testing.T) *inputClientTestHost {
	return &inputClientTestHost{t: t, fixture: fixture, now: fixture.start}
}

func (fixture inputClientTestFixture) submit(request SubmitInput, host *inputClientTestHost) (control.InputSubmission, error) {
	return SubmitWrappedInputWithHost(fixture.conn, fixture.settings, fixture.run, fixture.placement, request, fixture.deadline, host)
}

func (fixture inputClientTestFixture) reserve(t *testing.T, request SubmitInput, reason string) broker.InputOperation {
	t.Helper()
	digest, err := broker.InputPayloadDigest(fixture.run.RunID, request.Kind, request.Literal)
	if err != nil {
		t.Fatal(err)
	}
	var deferReason *string
	if reason != "" {
		deferReason = &reason
	}
	result, err := broker.ReserveInputWithProvenance(fixture.observer, fixture.run.Owner(), broker.NewInput{
		OperationKey: request.OperationKey, Kind: request.Kind, PayloadDigest: digest,
	}, deferReason)
	if err != nil || !result.Inserted {
		t.Fatalf("runner reservation = %+v, %v", result, err)
	}
	return result.Input
}

func (fixture inputClientTestFixture) assertNoReceipt(t *testing.T, request SubmitInput) {
	t.Helper()
	row, err := broker.FindInput(fixture.observer, fixture.run.RunID, request.OperationKey)
	if err != nil || row != nil {
		t.Fatalf("unexpected durable receipt = %+v, %v", row, err)
	}
}

type inputClientTestHost struct {
	t                *testing.T
	fixture          inputClientTestFixture
	now              time.Time
	captured         time.Time
	held, reacquire  bool
	calls            []string
	requests         []control.InputRequest
	onLock, onHealth func()
	onExchange       func(control.InputRequest) (control.InputReply, error)
}

const inputClientTestTicks = uint64(100 * time.Second)

func (host *inputClientTestHost) Now() time.Time { return host.now }
func (*inputClientTestHost) WallStamp() string   { return "2026-01-01T00:00:01Z" }

func (host *inputClientTestHost) Sample() (clock.Sample, error) {
	host.calls = append(host.calls, "sample")
	host.captured = host.now
	return clock.Sample{Before: host.now, After: host.now, MonotonicNS: inputClientTestTicks}, nil
}

func (host *inputClientTestHost) Lock(url string, placement broker.Placement, deadline time.Time) (InputPaneLock, error) {
	host.calls = append(host.calls, "lock")
	if host.onLock == nil || !deadline.Equal(host.fixture.deadline) || url != host.fixture.settings.DatabaseURL ||
		placement.MuxPaneID == nil || *placement.MuxPaneID != "%2" || placement.MuxSession != host.fixture.placement.MuxSession {
		host.t.Fatalf("unexpected pane lock request: %s, %+v, %v", url, placement, deadline)
	}
	host.held = true
	host.onLock()
	return host, nil
}

func (host *inputClientTestHost) Health(run broker.RunRecord, deadline time.Time) (control.HealthSnapshot, error) {
	host.calls = append(host.calls, "health")
	if host.onHealth == nil || !host.held || run.Owner() != host.fixture.run.Owner() || !deadline.Equal(host.fixture.deadline) {
		host.t.Fatal("unexpected health probe or missing pane ownership")
	}
	host.onHealth()
	return control.HealthSnapshot{Identity: artifact.ControlIdentityFromRun(run)}, nil
}

func (host *inputClientTestHost) Exchange(run broker.RunRecord, request control.InputRequest, deadline time.Time) (control.InputReply, error) {
	host.calls = append(host.calls, "exchange")
	host.requests = append(host.requests, request)
	if host.onExchange == nil || len(host.requests) != 1 || host.held || run.Owner() != host.fixture.run.Owner() || !deadline.Equal(host.fixture.deadline) {
		host.t.Fatal("unexpected exchange, retry, or pane lock still held")
	}
	return host.onExchange(request)
}

func (host *inputClientTestHost) ValidateBinding(url string, target panelock.Target) error {
	if url != host.fixture.settings.DatabaseURL || target.Backend != host.fixture.placement.Backend ||
		target.MuxSession != host.fixture.placement.MuxSession || target.MuxPaneID == nil || *target.MuxPaneID != "%2" {
		host.t.Fatalf("validated the wrong pane lock binding: %s, %+v", url, target)
	}
	return nil
}

func (host *inputClientTestHost) Release() error {
	if !host.held {
		host.t.Fatal("release without ownership")
	}
	host.calls = append(host.calls, "release")
	host.held = false
	return nil
}

func (host *inputClientTestHost) ReacquireWithin(deadline time.Time) (bool, error) {
	host.calls = append(host.calls, "reacquire")
	if host.held || deadline.Before(host.fixture.deadline) || deadline.Before(host.now.Add(time.Second)) {
		host.t.Fatalf("invalid bookkeeping reacquisition: held %t, deadline %v", host.held, deadline)
	}
	host.held = host.reacquire
	return host.held, nil
}

func (host *inputClientTestHost) Close() error {
	host.calls = append(host.calls, "close")
	host.held = false
	return nil
}

func (host *inputClientTestHost) assertWire(t *testing.T, wire control.InputRequest, request SubmitInput) {
	t.Helper()
	if !wire.Identity.Same(artifact.ControlIdentityFromRun(host.fixture.run)) || wire.Kind != "submit_prompt" ||
		wire.OperationKey != request.OperationKey || wire.Literal != request.Literal ||
		!host.captured.Equal(host.fixture.start) || wire.ExpiresAtMonoNS != inputClientTestTicks+uint64(host.fixture.deadline.Sub(host.fixture.start)) {
		t.Fatalf("submission wire mismatch: %+v", wire)
	}
}

func inputClientTestRequest(key string) SubmitInput {
	return SubmitInput{OperationKey: key, Kind: "prompt", Literal: "private text 日本語"}
}

func inputClientTestReply(row broker.InputOperation, status, stage string, reason *string) control.InputReply {
	delivery := row.Delivery()
	if status == "accepted" {
		delivery = broker.DeliveryProjection{Status: "submitted", Method: new(broker.DeliveryMethod("profile"))}
	}
	return control.InputReply{Submission: &control.InputSubmission{
		Status: status, Stage: stage, InputID: new(row.InputID), Reason: reason, Delivery: &delivery,
	}}
}

func assertInputClientFailure(t *testing.T, err error, message string, runID, inputID int64, operationKey string) {
	t.Helper()
	var failure *InputFailure
	if !errors.As(err, &failure) || failure.Cause == nil || failure.Cause.Error() != message {
		t.Fatalf("input failure = %v, want %q", err, message)
	}
	context := failure.Context
	if context.RunID == nil || *context.RunID != runID || context.OperationKey == nil || *context.OperationKey != operationKey ||
		(inputID == 0 && context.InputID != nil) || (inputID != 0 && (context.InputID == nil || *context.InputID != inputID)) {
		t.Fatalf("input failure context = %+v, want run %d, input %d, key %q", context, runID, inputID, operationKey)
	}
}
