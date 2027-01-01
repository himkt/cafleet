package runner

import (
	"encoding/json"
	"errors"
	"io"
	"reflect"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
)

const testDeliveryStallBound = 2 * time.Second

func TestDeliveryStallRestartsHeadWaitAfterInteraction(t *testing.T) {
	f, events := newDeliveryStallFixture(t)
	f.occupied = true
	f.paintComposer("")
	head := f.queue(t, "prompt:head", "first")
	tail := f.queue(t, "prompt:tail", "second")
	quiet := control.ObservationHealth{Visibility: "not_visible", Eligibility: "composer_empty"}
	trackDeliveryStall(t, f, quiet)
	f.now = f.now.Add(testDeliveryStallBound - time.Millisecond)
	trackDeliveryStall(t, f, quiet)
	assertDeliveryStallEvents(t, f, events)

	for _, gate := range []control.ObservationHealth{
		{Visibility: "visible", Eligibility: "hold:candidate"},
		{Visibility: "visible", Eligibility: "hold:interaction"},
		{Visibility: "not_visible", Eligibility: "hold:geometry", Geometry: &control.PaneGeometry{BelowMinimum: true}},
	} {
		trackDeliveryStall(t, f, gate)
		f.now = f.now.Add(testDeliveryStallBound)
		trackDeliveryStall(t, f, gate)
		assertDeliveryStallEvents(t, f, events)
	}

	waitingSince := f.now
	trackDeliveryStall(t, f, quiet)
	f.now = f.now.Add(testDeliveryStallBound - time.Millisecond)
	trackDeliveryStall(t, f, quiet)
	assertDeliveryStallEvents(t, f, events)
	f.now = f.now.Add(time.Millisecond)
	trackDeliveryStall(t, f, quiet)
	for range 3 {
		f.now = f.now.Add(testDeliveryStallBound)
		trackDeliveryStall(t, f, quiet)
	}
	assertDeliveryStallEvents(t, f, events, deliveryStallPayload{
		Kind: "input_delivery_stalled", InputID: strconv.AppendInt(nil, head.InputID, 10),
		BlockedBy: json.RawMessage("null"), WaitingSince: new(waitingSince.Format(time.RFC3339Nano)),
	})
	if f.native.output.bytes != "" || f.input(t, head.OperationKey).State != "ready" || f.input(t, tail.OperationKey).State != "ready" {
		t.Fatalf("head stall touched queued input: child bytes %q", f.native.output.bytes)
	}
}

func TestDeliveryStallPublishesBlockerAndRetriesInOrder(t *testing.T) {
	f, events := newDeliveryStallFixture(t)
	resultCalls, stallCalls := 0, 0
	f.coordinator.options.EnqueueDeliveryResult = func(result broker.UnpublishedDeliveryResult) error {
		resultCalls++
		if resultCalls == 1 {
			return errObservationWriterFull
		}
		return events.EnqueueDeliveryResult(result)
	}
	f.coordinator.options.EnqueueDeliveryStalled = func(inputID, blockedBy *int64, since time.Time) error {
		stallCalls++
		if stallCalls == 1 {
			return errObservationWriterFull
		}
		return events.EnqueueDeliveryStalled(inputID, blockedBy, since)
	}
	f.paintComposer("")
	f.admitImmediate(t, f.request("submit_prompt", "prompt:blocker", "abcdef"))
	f.native.failPrefix = 3
	for range 16 {
		advanceDeliveryStall(t, f)
		if resultCalls > 0 {
			break
		}
	}
	blocker := f.input(t, "prompt:blocker")
	if resultCalls != 1 || blocker.State != "uncertain" || blocker.StopCause == nil || *blocker.StopCause != "write_failed" || f.native.output.bytes != "abc" {
		t.Fatalf("first result backpressure = %d offers, receipt %+v, child bytes %q", resultCalls, blocker, f.native.output.bytes)
	}
	if stage := f.coordinator.RetainedDeliveryStage(blocker.InputID); stage != "partial" {
		t.Fatalf("retained blocker stage = %q, want partial", stage)
	}
	assertDeliveryStallEvents(t, f, events)
	f.paintComposer("")
	following := f.queue(t, "prompt:following", "next")
	quiet := control.ObservationHealth{Visibility: "not_visible", Eligibility: "composer_empty"}
	waitingSince := f.now
	trackDeliveryStall(t, f, quiet)
	advanceDeliveryStall(t, f)
	firstResult := deliveryStallResult(blocker.InputID, "uncertain", "partial")
	firstResult.Cause = &deliveryStallCause{Kind: "write_failed"}
	assertDeliveryStallEvents(t, f, events, firstResult)

	f.now = waitingSince.Add(testDeliveryStallBound - time.Millisecond)
	trackDeliveryStall(t, f, quiet)
	assertDeliveryStallEvents(t, f, events, firstResult)
	f.now = f.now.Add(time.Millisecond)
	trackDeliveryStall(t, f, quiet)
	if stallCalls != 1 {
		t.Fatalf("blocked stall reached the sink %d times at the bound, want one backpressured offer", stallCalls)
	}
	assertDeliveryStallEvents(t, f, events, firstResult)
	f.now = f.now.Add(50 * time.Millisecond)
	trackDeliveryStall(t, f, quiet)
	blockedStall := deliveryStallPayload{Kind: "input_delivery_stalled", InputID: json.RawMessage("null"),
		BlockedBy: strconv.AppendInt(nil, blocker.InputID, 10), WaitingSince: new(waitingSince.Format(time.RFC3339Nano))}
	for range 3 {
		f.now = f.now.Add(testDeliveryStallBound)
		trackDeliveryStall(t, f, quiet)
		advanceDeliveryStall(t, f)
	}
	assertDeliveryStallEvents(t, f, events, firstResult, blockedStall)
	if stallCalls != 2 || resultCalls != 2 || f.input(t, following.OperationKey).State != "ready" || f.native.output.bytes != "abc" {
		t.Fatalf("blocked follower = child bytes %q, result offers %d, stall offers %d", f.native.output.bytes, resultCalls, stallCalls)
	}

	request := f.request("receipt", "", "")
	request.Action, request.InputID, request.ExpectedState = "reconcile", blocker.InputID, "uncertain"
	request.Disposition, request.EvidenceRef = "abandoned_uncertain", "fixture:inspected"
	reply, err := f.receive(t, request)
	if err != nil || reply == nil || reply.Receipt == nil || reply.Receipt.Status != "settled" {
		t.Fatalf("blocker reconciliation = %+v, %v", reply, err)
	}
	trackDeliveryStall(t, f, quiet)
	f.until(t, func() bool { return f.native.output.bytes == "abcnext" })
	f.paintComposer("next")
	f.now = f.now.Add(time.Second)
	f.until(t, func() bool { return f.native.output.bytes == "abcnext\r" })
	f.paintComposer("")
	f.until(t, func() bool { return f.input(t, following.OperationKey).State == "accepted" })
	for range 3 {
		trackDeliveryStall(t, f, quiet)
		advanceDeliveryStall(t, f)
	}
	assertDeliveryStallEvents(t, f, events, firstResult, blockedStall, deliveryStallResult(following.InputID, "submitted", "submitted"))
	if stallCalls != 2 || resultCalls != 3 || f.native.output.bytes != "abcnext\r" {
		t.Fatalf("completed follower = child bytes %q, result offers %d, stall offers %d", f.native.output.bytes, resultCalls, stallCalls)
	}
}

func newDeliveryStallFixture(t *testing.T) (*coordinatorFixture, *serviceEvents) {
	t.Helper()
	f := newCoordinatorFixture(t)
	f.now = time.Date(2027, 1, 1, 0, 1, 0, 0, time.UTC)
	conn := openObservationWriteDB(t, f.run.DatabaseIdentity.CanonicalPath())
	writer, err := NewObservationWriter(conn, f.run)
	if err != nil {
		t.Fatal(err)
	}
	events := &serviceEvents{run: f.run, controller: &ObservationController{started: true}, writer: writer, wake: make(chan struct{}, 1)}
	options := f.coordinator.options
	options.DeliveryStallBound = testDeliveryStallBound
	options.EnqueueDeliveryResult = events.EnqueueDeliveryResult
	options.EnqueueDeliveryStalled = events.EnqueueDeliveryStalled
	f.coordinator, err = NewInputCoordinator(f.conn, options)
	if err != nil {
		t.Fatal(err)
	}
	return f, events
}

func trackDeliveryStall(t *testing.T, f *coordinatorFixture, health control.ObservationHealth) {
	t.Helper()
	if err := f.coordinator.HousekeepQueue(f.deadline()); err != nil && !errors.Is(err, errObservationWriterFull) {
		t.Fatal(err)
	}
	if err := f.coordinator.TrackDeliveryWait(health, f.deadline()); err != nil && !errors.Is(err, errObservationWriterFull) {
		t.Fatal(err)
	}
}

func advanceDeliveryStall(t *testing.T, f *coordinatorFixture) {
	t.Helper()
	f.now = f.now.Add(50 * time.Millisecond)
	_, err := f.coordinator.Advance(f.turn(t), f.deadline())
	if err != nil && !errors.Is(err, errObservationWriterFull) && !strings.Contains(err.Error(), io.ErrClosedPipe.Error()) {
		t.Fatal(err)
	}
}

type deliveryStallCause struct {
	Kind string `json:"kind"`
}

type deliveryStallPayload struct {
	Kind         string                     `json:"kind"`
	InputID      json.RawMessage            `json:"input_id"`
	BlockedBy    json.RawMessage            `json:"blocked_by_input_id"`
	WaitingSince *string                    `json:"waiting_since"`
	Delivery     *broker.DeliveryProjection `json:"delivery"`
	Stage        string                     `json:"stage"`
	Cause        *deliveryStallCause        `json:"cause"`
}

func deliveryStallResult(id int64, status broker.DeliveryStatus, stage string) deliveryStallPayload {
	return deliveryStallPayload{Kind: "input_delivery_result", InputID: strconv.AppendInt(nil, id, 10),
		Delivery: &broker.DeliveryProjection{Status: status, Method: new(broker.DeliveryMethod("profile"))}, Stage: stage}
}

func assertDeliveryStallEvents(t *testing.T, f *coordinatorFixture, events *serviceEvents, want ...deliveryStallPayload) {
	t.Helper()
	admitted, err := events.admitFinalEvents()
	if err != nil || !admitted {
		t.Fatalf("admit delivery events: %t, %v", admitted, err)
	}
	for range events.writer.Status().PendingCount {
		if err := events.writer.Step(time.Now().Add(time.Second), f.now.Format(time.RFC3339Nano)); err != nil {
			t.Fatal(err)
		}
	}
	stmt, _, err := f.reader.Prepare(`SELECT event_seq, payload_json, message_id, archive_reason FROM member_runtime_events
		WHERE run_id=? ORDER BY event_seq`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.BindInt64(1, f.run.RunID); err != nil {
		t.Fatal(err)
	}
	count := 0
	for stmt.Step() {
		var got deliveryStallPayload
		if err := json.Unmarshal([]byte(stmt.ColumnText(1)), &got); err != nil {
			t.Fatal(err)
		}
		if got.WaitingSince != nil {
			waitingSince, err := time.Parse(time.RFC3339Nano, *got.WaitingSince)
			if err != nil {
				t.Fatal(err)
			}
			got.WaitingSince = new(waitingSince.UTC().Format(time.RFC3339Nano))
		}
		if count >= len(want) {
			t.Fatalf("unexpected delivery event %d: %s", stmt.ColumnInt64(0), stmt.ColumnText(1))
		}
		if stmt.ColumnInt64(0) != int64(count+1) || stmt.ColumnInt64(2) <= 0 || stmt.ColumnText(3) != "" || !reflect.DeepEqual(got, want[count]) {
			t.Fatalf("delivery event %d = %s, message ID %d, archive reason %q; want %+v", count+1, stmt.ColumnText(1), stmt.ColumnInt64(2), stmt.ColumnText(3), want[count])
		}
		count++
	}
	if err := stmt.Err(); err != nil || count != len(want) {
		t.Fatalf("read %d delivery events, want %d: %v", count, len(want), err)
	}
}
