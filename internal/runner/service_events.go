package runner

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"os"
	"reflect"
	"slices"
	"sync/atomic"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/himkt/cafleet/internal/terminal"
	"github.com/ncruces/go-sqlite3"
)

const (
	serviceEventAttempt       = 25 * time.Millisecond
	serviceEventRetry         = 2 * time.Millisecond
	serviceDiagnosticCapacity = 32
)

type serviceEvents struct {
	run                   broker.RunRecord
	controller            *ObservationController
	writer                *ObservationWriter
	latest                ObservationFrame
	drafts                []TransitionDraft
	delivery              []TransitionDraft
	terminal              []TransitionDraft
	enqueueStoppedResults func(time.Time) error
	gapReason             ObservationFailure
	unsavedGap            uint64
	sealed                bool
	shutdown              atomic.Pointer[time.Time]
	diagnostics           serviceDiagnostics
	flushing              *serviceDiagnosticRequest
	echo                  *diagnosticEcho

	wake     chan struct{}
	progress chan struct{}
	cleanup  chan serviceCleanupRequest
	flush    chan *serviceDiagnosticRequest
	done     chan struct{}
	cancel   context.CancelFunc
	closeErr error
}

type serviceCleanupRequest struct {
	outcome     lifecycle.ShutdownOutcome
	deadline    time.Time
	reply       chan error
	diagnostics serviceDiagnostics
	lock        *artifact.RunLock
	preview     *servicePreviewRetirement
}

type servicePreviewRetirement struct {
	run       broker.RunRecord
	placement broker.Placement
	attempt   *broker.PreviewAttempt
}

type serviceDiagnostics struct {
	entries []broker.RunnerDiagnosticEntry
	dropped uint64
}

type serviceDiagnosticRequest struct {
	batch serviceDiagnostics
	reply chan error
}

func newServiceEvents(run broker.RunRecord, deadline time.Time) (*serviceEvents, error) {
	observer, err := NewObservationController(run)
	if err != nil {
		return nil, err
	}
	conn, err := storage.Invocation(run.DatabaseIdentity.CanonicalPath(), deadline)
	if err != nil {
		return nil, err
	}
	var writer *ObservationWriter
	err = storage.WithBudget(conn, deadline, func() (err error) {
		writer, err = NewObservationWriter(conn, run)
		return err
	})
	if err != nil {
		return nil, errors.Join(err, conn.Close())
	}
	if !writer.run.DatabaseIdentity.Same(run.DatabaseIdentity) {
		return nil, errors.Join(errors.New("observation connection database identity changed"), conn.Close())
	}
	ctx, cancel := context.WithCancel(context.Background())
	events := &serviceEvents{run: run, controller: observer, writer: writer, wake: make(chan struct{}, 1),
		progress: make(chan struct{}, 1), cleanup: make(chan serviceCleanupRequest), flush: make(chan *serviceDiagnosticRequest),
		done: make(chan struct{}), cancel: cancel}
	observer.requestReady = func() bool {
		return events.shutdown.Load() == nil && events.InputHealth().Eligibility == "hold:interaction"
	}
	events.startDiagnosticEcho(os.Stderr, terminal.IsTerminal(os.Stderr))
	go events.runWorker(ctx, conn, run)
	return events, nil
}

func (events *serviceEvents) Started(run broker.RunRecord) error {
	if err := events.controller.Started(run); err != nil {
		return err
	}
	events.run = run
	return nil
}

func (events *serviceEvents) Observe(snapshot TransportSnapshot) error {
	return events.process(snapshot, false)
}

func (events *serviceEvents) Poll(snapshot TransportSnapshot) error {
	events.flushDiagnostics()
	return events.process(snapshot, true)
}

func (events *serviceEvents) View() detector.View { return events.latest.View }

func (events *serviceEvents) Controller() *ObservationController { return events.controller }

func (events *serviceEvents) NextDeadline() *time.Time {
	return cloneObservationField(events.controller.update.NextDeadline)
}

func (events *serviceEvents) CurrentRequest() *ObservedRequest {
	return events.controller.CurrentRequest()
}

func (events *serviceEvents) RecordInputDiagnostic(source, detail string) {
	at := previewStamp(time.Now())
	entry := broker.RunnerDiagnosticEntry{Source: broker.RunnerDiagnosticSource(source), Message: broker.DiagnosticText(detail),
		FirstAt: at, LastAt: at, Count: 1}
	events.diagnostics.merge(entry)
	events.flushDiagnostics()
	events.echo.offer(entry.Source, entry.Message)
}

func (buffer *serviceDiagnostics) drop(count uint64) {
	if math.MaxUint64-buffer.dropped < count {
		panic("runner diagnostic overflow count exhausted")
	}
	buffer.dropped += count
}

func (buffer *serviceDiagnostics) merge(entry broker.RunnerDiagnosticEntry) {
	for i := range buffer.entries {
		held := &buffer.entries[i]
		if held.Source == entry.Source && held.Message == entry.Message {
			if math.MaxInt64-held.Count < entry.Count {
				panic("runner diagnostic count exhausted")
			}
			held.Count += entry.Count
			held.FirstAt = min(held.FirstAt, entry.FirstAt)
			held.LastAt = max(held.LastAt, entry.LastAt)
			return
		}
	}
	if len(buffer.entries) == serviceDiagnosticCapacity {
		buffer.drop(uint64(buffer.entries[0].Count))
		copy(buffer.entries, buffer.entries[1:])
		buffer.entries[len(buffer.entries)-1] = entry
		return
	}
	buffer.entries = append(buffer.entries, entry)
}

func (events *serviceEvents) flushDiagnostics() {
	if events.flushing != nil {
		select {
		case err := <-events.flushing.reply:
			events.completeDiagnosticFlush(err)
		default:
			return
		}
	}
	if events.shutdown.Load() != nil || len(events.diagnostics.entries) == 0 && events.diagnostics.dropped == 0 {
		return
	}
	request := &serviceDiagnosticRequest{batch: events.diagnostics, reply: make(chan error, 1)}
	select {
	case events.flush <- request:
		events.flushing, events.diagnostics = request, serviceDiagnostics{}
	default:
	}
}

func (events *serviceEvents) completeDiagnosticFlush(err error) {
	batch := events.flushing.batch
	events.flushing = nil
	if err == nil {
		return
	}
	if transientObservationWrite(err) {
		batch.drop(events.diagnostics.dropped)
		for _, entry := range events.diagnostics.entries {
			batch.merge(entry)
		}
		events.diagnostics = batch
		return
	}
	events.diagnostics.drop(batch.dropped)
	for _, entry := range batch.entries {
		events.diagnostics.drop(uint64(entry.Count))
	}
}

func (events *serviceEvents) InputHealth() control.ObservationHealth {
	status := events.writer.Status()
	status.PendingCount += uint64(len(events.drafts) + len(events.delivery))
	health := events.controller.Health(status)
	if events.gapReason != "" && status.Diagnostic == nil && !status.Fenced {
		health.Diagnostic = new(string(events.gapReason))
	}
	if events.shutdown.Load() != nil && health.Eligibility != "hold:gap" {
		health.Eligibility = "hold:observer_unavailable"
	}
	return health
}

func (events *serviceEvents) process(snapshot TransportSnapshot, poll bool) error {
	if events.sealed {
		return nil
	}
	frame := ObservationFrame{View: detector.View{Screen: snapshot.Screen, PaintedCols: snapshot.Screen.Cols,
		CursorKnown: true, AlternateScreenKnown: true}, OutputSeq: snapshot.OutputSequence}
	now := time.Now()
	moment := ObservationMoment{Monotonic: now, ObservedAt: previewStamp(now)}
	if err := events.controller.order.check(frame.OutputSeq, moment); err != nil {
		return err
	}
	newPaint := !poll || frame.OutputSeq != events.latest.OutputSeq
	events.latest = frame
	ready, err := events.admitDrafts(&events.drafts)
	if err != nil {
		return err
	}
	status := events.writer.Status()
	if status.Fenced {
		return errObservationWriterFenced
	}
	if !ready || status.Diagnostic != nil {
		if newPaint {
			return events.recordGap(ObservationSinkFailure, moment)
		}
		return nil
	}
	if status.GapOpenSince != nil {
		if err := events.resume(moment.ObservedAt); err != nil {
			if errors.Is(err, errObservationWriterFull) {
				if newPaint {
					return events.recordGap(events.gapReason, moment)
				}
				return nil
			}
			return err
		}
		poll = false
	}
	ready, err = events.admitDrafts(&events.delivery)
	if err != nil {
		return err
	}
	if !ready {
		if newPaint {
			return events.recordGap(ObservationSinkFailure, moment)
		}
		return nil
	}
	var update EpisodeUpdate
	if poll {
		update, err = events.controller.Poll(frame, moment)
	} else {
		update, err = events.controller.Observe(frame, moment)
	}
	if err != nil {
		var failure ObservationFailure
		if errors.As(err, &failure) {
			return events.recordGap(failure, moment)
		}
		return err
	}
	events.drafts = append(events.drafts, update.Transitions...)
	_, err = events.admitDrafts(&events.drafts)
	return err
}

func (events *serviceEvents) recordGap(reason ObservationFailure, moment ObservationMoment) error {
	if events.unsavedGap == math.MaxUint64 {
		return errors.New("observation gap count exhausted")
	}
	if err := events.writer.RecordGap(reason, moment.ObservedAt); err != nil {
		return err
	}
	if events.gapReason == "" {
		events.gapReason = reason
	}
	events.unsavedGap++
	events.controller.tracker.ResetObservation()
	events.controller.request, events.controller.answers = nil, nil
	events.controller.update = EpisodeUpdate{Visibility: "unknown", Eligibility: "hold:unknown"}
	if events.controller.tracker.active != nil {
		events.controller.update.Visibility = "obscured"
	}
	return nil
}

func (events *serviceEvents) resume(at string) error {
	if err := events.writer.Resume(at, events.latest.OutputSeq); err != nil {
		return err
	}
	events.gapReason, events.unsavedGap = "", 0
	notifyServiceEvent(events.wake)
	return nil
}

func (events *serviceEvents) admitDrafts(drafts *[]TransitionDraft) (bool, error) {
	for len(*drafts) > 0 {
		seq, err := events.writer.NextSequence()
		if err != nil {
			return false, err
		}
		transition, err := Materialize((*drafts)[0], seq)
		if err != nil {
			return false, err
		}
		if err := events.writer.Submit(transition); err != nil {
			if errors.Is(err, errObservationWriterFull) {
				return false, nil
			}
			return false, err
		}
		(*drafts)[0] = TransitionDraft{}
		*drafts = (*drafts)[1:]
		notifyServiceEvent(events.wake)
	}
	return true, nil
}

func (events *serviceEvents) GateShutdown(deadline time.Time) {
	if cutoff := events.shutdown.Load(); cutoff == nil || deadline.Before(*cutoff) {
		events.shutdown.Store(&deadline)
	}
	notifyServiceEvent(events.wake)
}

func (events *serviceEvents) FinishEventsUntil(deadline time.Time, native *lifecycle.ChildExit) (uint64, uint64, error) {
	events.GateShutdown(deadline)
	deadline = minServiceDeadline(deadline, *events.shutdown.Load())
	if !events.sealed {
		if native != nil && events.controller.started {
			if err := events.stageExit(*native, deadline); err != nil {
				return events.eventCounts(err)
			}
		} else if events.enqueueStoppedResults != nil {
			if err := events.enqueueStoppedResults(deadline); err != nil {
				return events.eventCounts(err)
			}
		}
		events.sealed = true
	}
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	for time.Now().Before(deadline) {
		admitted, err := events.admitFinalEvents()
		if err != nil {
			return events.eventCounts(err)
		}
		status := events.writer.Status()
		if status.Fenced {
			return events.eventCounts(errObservationWriterFenced)
		}
		if admitted && status.PendingCount == 0 {
			return events.eventCounts(nil)
		}
		select {
		case <-events.progress:
		case <-events.done:
			return events.eventCounts(errors.New("event persistence worker stopped"))
		case <-timer.C:
			return events.eventCounts(nil)
		}
	}
	return events.eventCounts(nil)
}

func (events *serviceEvents) admitFinalEvents() (bool, error) {
	ready, err := events.admitDrafts(&events.drafts)
	if err != nil || !ready {
		return false, err
	}
	if events.writer.Status().GapOpenSince != nil {
		if err := events.resume(previewStamp(time.Now())); err != nil {
			if errors.Is(err, errObservationWriterFull) {
				return false, nil
			}
			return false, err
		}
	}
	ready, err = events.admitDrafts(&events.delivery)
	if err != nil || !ready {
		return false, err
	}
	return events.admitDrafts(&events.terminal)
}

func (events *serviceEvents) stageExit(native lifecycle.ChildExit, deadline time.Time) error {
	at := previewStamp(time.Now())
	evidence, err := broker.RunEvidence(events.run, "runner-lifecycle", events.latest.OutputSeq)
	if err != nil {
		return err
	}
	cause, err := json.Marshal(native.Cause())
	if err != nil {
		return err
	}
	update, err := events.controller.tracker.Finish(at)
	if err != nil {
		return err
	}
	events.controller.update = EpisodeUpdate{Visibility: update.Visibility, Eligibility: update.Eligibility}
	events.terminal = append(events.terminal, update.Transitions...)
	if events.enqueueStoppedResults != nil {
		if err := events.enqueueStoppedResults(deadline); err != nil {
			return err
		}
	}
	events.terminal = append(events.terminal, TransitionDraft{RunID: events.run.RunID, Kind: "runner_exited",
		ObservedAt: previewStamp(time.Now()), EvidenceJSON: evidence, CauseJSON: cause})
	return nil
}

func (events *serviceEvents) eventCounts(err error) (uint64, uint64, error) {
	return events.writer.Status().PendingCount + uint64(len(events.drafts)+len(events.delivery)+len(events.terminal)), events.unsavedGap, err
}

func (events *serviceEvents) RecordCleanup(outcome lifecycle.ShutdownOutcome, deadline time.Time,
	lock *artifact.RunLock, preview *servicePreviewRetirement) (err error) {
	defer func() {
		for _, detail := range outcome.Diagnostics {
			events.echo.offer("shutdown", broker.DiagnosticText(detail))
		}
		if err != nil {
			events.echo.offer("shutdown", broker.DiagnosticText("cleanup evidence pending: "+err.Error()))
		}
	}()
	if cutoff := events.shutdown.Load(); cutoff != nil {
		deadline = minServiceDeadline(deadline, *cutoff)
	}
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	if events.flushing != nil {
		select {
		case err := <-events.flushing.reply:
			events.completeDiagnosticFlush(err)
		case <-events.done:
			return errors.New("event persistence worker stopped")
		case <-timer.C:
			return errTransportDeadline
		}
	}
	diagnostics := serviceDiagnostics{entries: slices.Clone(events.diagnostics.entries), dropped: events.diagnostics.dropped}
	request := serviceCleanupRequest{
		outcome: outcome, deadline: deadline, reply: make(chan error, 1), diagnostics: diagnostics,
		lock: lock, preview: preview,
	}
	select {
	case events.cleanup <- request:
	case <-events.done:
		return errors.New("event persistence worker stopped")
	case <-timer.C:
		return errTransportDeadline
	}
	select {
	case err := <-request.reply:
		if err == nil {
			events.diagnostics = serviceDiagnostics{}
		}
		return err
	case <-events.done:
		return errors.New("event persistence worker stopped")
	case <-timer.C:
		return errTransportDeadline
	}
}

func (events *serviceEvents) Close() error {
	events.echo.stop()
	events.cancel()
	<-events.done
	return events.closeErr
}

func (events *serviceEvents) runWorker(ctx context.Context, conn *sqlite3.Conn, run broker.RunRecord) {
	defer close(events.done)
	defer func() { events.closeErr = conn.Close() }()
	conn.SetInterrupt(ctx)
	for ctx.Err() == nil {
		select {
		case <-ctx.Done():
			return
		case request := <-events.cleanup:
			request.reply <- persistServiceCleanup(conn, run, request.outcome, request.diagnostics, request.deadline, request.lock, request.preview)
		case request := <-events.flush:
			now := time.Now()
			deadline := now.Add(serviceEventAttempt)
			if cutoff := events.shutdown.Load(); cutoff != nil {
				deadline = minServiceDeadline(deadline, *cutoff)
			}
			request.reply <- storage.WithBudget(conn, deadline, func() error {
				err := broker.PersistRunnerDiagnostics(conn, run.Owner(), request.batch.entries, request.batch.dropped, previewStamp(now))
				if interrupted := conn.GetInterrupt().Err(); interrupted != nil && errors.Is(err, sqlite3.INTERRUPT) {
					return interrupted
				}
				return err
			})
		case <-events.wake:
			events.stepWriter(ctx)
		}
	}
}

func (events *serviceEvents) stepWriter(ctx context.Context) {
	status := events.writer.Status()
	if status.PendingCount == 0 || status.Fenced {
		return
	}
	now := time.Now()
	deadline := now.Add(serviceEventAttempt)
	if cutoff := events.shutdown.Load(); cutoff != nil {
		deadline = minServiceDeadline(deadline, *cutoff)
	}
	if !now.Before(deadline) {
		return
	}
	err := events.writer.Step(deadline, previewStamp(now))
	notifyServiceEvent(events.progress)
	status = events.writer.Status()
	if status.PendingCount == 0 || status.Fenced {
		return
	}
	if err != nil {
		timer := time.NewTimer(serviceEventRetry)
		defer timer.Stop()
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
		}
	}
	notifyServiceEvent(events.wake)
}

func notifyServiceEvent(signal chan<- struct{}) {
	select {
	case signal <- struct{}{}:
	default:
	}
}

func minServiceDeadline(a, b time.Time) time.Time {
	if b.Before(a) {
		return b
	}
	return a
}

func persistServiceCleanup(conn *sqlite3.Conn, run broker.RunRecord, outcome lifecycle.ShutdownOutcome,
	diagnostics serviceDiagnostics, deadline time.Time, lock *artifact.RunLock, preview *servicePreviewRetirement) error {
	return storage.WithBudget(conn, deadline, func() (err error) {
		tx, err := conn.BeginImmediate()
		if err != nil {
			return err
		}
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		current, err := broker.ValidateOwner(conn, run.Owner())
		if err != nil {
			return err
		}
		if err := lock.Validate(conn, current.Owner()); err != nil {
			return err
		}
		if current.ChildPID != nil && outcome.CleanupState == "complete" {
			if err := requireServiceExit(conn, current, outcome.NativeExit); err != nil {
				return err
			}
		}
		at := previewStamp(time.Now())
		retired, err := retireServicePreview(conn, current, preview)
		if err != nil {
			return err
		}
		if err := updateServiceCleanup(conn, current, outcome, at); err != nil {
			return err
		}
		for _, detail := range outcome.Diagnostics {
			diagnostics.merge(broker.RunnerDiagnosticEntry{Source: "shutdown", Message: broker.DiagnosticText(detail), FirstAt: at, LastAt: at, Count: 1})
		}
		if retired != nil {
			diagnostics.entries = append(diagnostics.entries, broker.RunnerDiagnosticEntry{
				Source: "preview_sweep", Message: fmt.Sprintf("message %d: reserved preview retired at runner shutdown", *retired),
				FirstAt: at, LastAt: at, Count: 1,
			})
		}
		if err := broker.PersistRunnerDiagnosticsInTransaction(conn, current, diagnostics.entries, diagnostics.dropped, at); err != nil {
			return err
		}
		if err := current.DatabaseIdentity.CheckFile(conn); err != nil {
			return err
		}
		if err := conn.GetInterrupt().Err(); err != nil {
			return err
		}
		return tx.Commit()
	})
}

func retireServicePreview(conn *sqlite3.Conn, run broker.RunRecord, preview *servicePreviewRetirement) (*int64, error) {
	var attempt *broker.PreviewAttempt
	if preview != nil && preview.attempt != nil {
		if !lifecycle.SameStableRunIdentity(run, preview.run) {
			return nil, errors.New("receipt current run identity changed")
		}
		if err := preview.validatePlacement(conn, run); err != nil {
			return nil, err
		}
		attempt = preview.attempt
	}
	retired, err := broker.RetirePreview(conn, run.MemberID, attempt)
	if err != nil || retired == nil {
		return retired, err
	}
	if preview == nil {
		return nil, errors.New("reserved preview requires a started Member")
	}
	if err := preview.validatePlacement(conn, run); err != nil {
		return nil, err
	}
	return retired, nil
}

func (preview *servicePreviewRetirement) validatePlacement(conn *sqlite3.Conn, run broker.RunRecord) error {
	member, err := broker.GetMember(conn, run.MemberID, run.FleetID)
	if err != nil {
		return err
	}
	if member == nil || !reflect.DeepEqual(member.Placement, preview.placement) {
		return errors.New("preview member placement changed")
	}
	return nil
}

func updateServiceCleanup(conn *sqlite3.Conn, run broker.RunRecord, outcome lifecycle.ShutdownOutcome, at string) (err error) {
	diagnostics := outcome.Diagnostics
	if diagnostics == nil {
		diagnostics = []string{}
	}
	encoded, err := json.Marshal(diagnostics)
	if err != nil {
		return err
	}
	stmt, _, err := conn.Prepare(`UPDATE member_runs SET cleanup_state=?1, cleanup_diagnostics_json=?2, last_health_at=?3,
		status=CASE WHEN child_pid IS NULL THEN 'failed' ELSE status END,
		ended_at=CASE WHEN child_pid IS NULL THEN COALESCE(ended_at,?3) ELSE ended_at END WHERE run_id=?4 AND owner_epoch=?5`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindText(1, outcome.CleanupState), stmt.BindText(2, string(encoded)), stmt.BindText(3, at),
		stmt.BindInt64(4, run.RunID), stmt.BindInt64(5, run.OwnerEpoch)); err != nil {
		return err
	}
	if err := stmt.Exec(); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return errors.New("cleanup lost runtime ownership")
	}
	return nil
}

func requireServiceExit(conn *sqlite3.Conn, run broker.RunRecord, native *lifecycle.ChildExit) (err error) {
	const noExit = "started child has no matching durable exit evidence"
	if native == nil || run.Status != "exited" || run.EndedAt == nil {
		return errors.New(noExit)
	}
	stmt, _, err := conn.Prepare(`SELECT event_id FROM member_runtime_events
		WHERE run_id=?1 AND kind='runner_exited' ORDER BY event_seq DESC LIMIT 1`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, run.RunID); err != nil {
		return err
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return err
		}
		return errors.New(noExit)
	}
	event, err := broker.GetEvent(conn, stmt.ColumnInt64(0))
	if err != nil {
		return err
	}
	var payload struct {
		Cause lifecycle.NativeExitCause `json:"cause"`
	}
	if err := json.Unmarshal(event.Event.PayloadJSON, &payload); err != nil {
		return fmt.Errorf("read runtime exit result: %w", err)
	}
	want := native.Cause()
	if payload.Cause.Kind != want.Kind || !sameObservationValue(payload.Cause.ExitCode, want.ExitCode) ||
		!sameObservationValue(payload.Cause.ExitSignal, want.ExitSignal) ||
		want.ExitCode != nil && (run.ExitCode == nil || *run.ExitCode != int64(*want.ExitCode)) ||
		want.ExitSignal != nil && run.ExitCode != nil {
		return errors.New(noExit)
	}
	return nil
}
