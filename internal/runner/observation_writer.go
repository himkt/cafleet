package runner

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"sync"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const observationQueueCapacity = 128

var (
	errObservationWriterFenced  = errors.New("event writer is fenced")
	errObservationWriterFull    = errors.New("runtime observation queue is full")
	errObservationSequenceLimit = errors.New("runtime event sequence exhausted")
)

type ObservationWriterStatus struct {
	PendingCount, GapCount   uint64
	GapOpenSince, Diagnostic *string
	Fenced                   bool
}

type observationGap struct {
	startedAt string
	reason    ObservationFailure
	count     int64
}

type ObservationWriter struct {
	conn *sqlite3.Conn
	run  broker.RunRecord

	mu         sync.Mutex
	pending    []broker.ObservedTransition
	sequence   int64
	gap        *observationGap
	gapCount   uint64
	diagnostic *string
	fenced     bool
	stepping   bool
}

func NewObservationWriter(conn *sqlite3.Conn, run broker.RunRecord) (*ObservationWriter, error) {
	if !conn.GetAutocommit() {
		return nil, errors.New("event writer requires a dedicated connection outside a transaction")
	}
	if run.OwnerKind != "runner" {
		return nil, errors.New("event writer requires runner ownership")
	}
	writer := &ObservationWriter{conn: conn}
	err := storage.WithBudget(conn, time.Now().Add(time.Second), func() (err error) {
		tx := conn.Begin()
		defer func() { err = errors.Join(err, tx.Rollback()) }()
		writer.run, err = broker.ValidateOwner(conn, run.Owner())
		if err != nil {
			return err
		}
		latest, err := broker.LatestEventSeq(conn, run.RunID)
		if err != nil {
			return err
		}
		if latest != nil {
			if *latest <= 0 {
				return errors.New("stored event sequence must be positive")
			}
			writer.sequence = *latest
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return writer, nil
}

func (writer *ObservationWriter) NextSequence() (int64, error) {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	return writer.nextSequence()
}

func (writer *ObservationWriter) pendingDeliveryKeys() map[deliveryEventKey]struct{} {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	keys := make(map[deliveryEventKey]struct{})
	for _, transition := range writer.pending {
		if key, ok := deliveryEventIdentity(transition.Kind, transition.CauseJSON); ok {
			keys[key] = struct{}{}
		}
	}
	return keys
}

func (writer *ObservationWriter) nextSequence() (int64, error) {
	switch {
	case writer.fenced:
		return 0, errObservationWriterFenced
	case writer.sequence == math.MaxInt64:
		return 0, errObservationSequenceLimit
	default:
		return writer.sequence + 1, nil
	}
}

func (writer *ObservationWriter) Submit(transition broker.ObservedTransition) error {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	sequence, err := writer.nextSequence()
	if err != nil {
		return err
	}
	if transition.EventSeq != sequence {
		return fmt.Errorf("event writer expected sequence %d, got %d", sequence, transition.EventSeq)
	}
	if len(writer.pending) == observationQueueCapacity {
		return errObservationWriterFull
	}
	if err := broker.ValidateTransition(writer.run, transition); err != nil {
		return err
	}
	transition.EvidenceJSON = bytes.Clone(transition.EvidenceJSON)
	transition.CauseJSON = bytes.Clone(transition.CauseJSON)
	transition.EpisodeSeq = cloneObservationField(transition.EpisodeSeq)
	transition.Classification = cloneObservationField(transition.Classification)
	transition.CloseReason = cloneObservationField(transition.CloseReason)
	writer.pending = append(writer.pending, transition)
	writer.sequence = sequence
	return nil
}

func cloneObservationField[T any](value *T) *T {
	if value == nil {
		return nil
	}
	return new(*value)
}

func (writer *ObservationWriter) RecordGap(reason ObservationFailure, observedAt string) error {
	switch reason {
	case ObservationParserFailure, ObservationDetectorFailure, ObservationSinkFailure:
	default:
		return fmt.Errorf("unknown observation failure %q", reason)
	}
	if _, err := observationWallTime(observedAt); err != nil {
		return err
	}
	writer.mu.Lock()
	defer writer.mu.Unlock()
	if writer.fenced {
		return errObservationWriterFenced
	}
	if writer.gapCount == math.MaxUint64 || writer.gap != nil && writer.gap.count == math.MaxInt64 {
		return errors.New("observation gap count exhausted")
	}
	if writer.gap == nil {
		writer.gap = &observationGap{startedAt: observedAt, reason: reason}
	}
	writer.gap.count++
	writer.gapCount++
	return nil
}

func (writer *ObservationWriter) Resume(observedAt string, screenSeq uint64) error {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	if writer.fenced {
		return errObservationWriterFenced
	}
	if writer.gap == nil {
		return nil
	}
	if len(writer.pending) > observationQueueCapacity-2 {
		return errObservationWriterFull
	}
	if writer.sequence > math.MaxInt64-2 {
		return errObservationSequenceLimit
	}
	ended, err := observationWallTime(observedAt)
	if err != nil {
		return err
	}
	gap := writer.gap
	started, err := observationWallTime(gap.startedAt)
	if err != nil {
		return err
	}
	if ended.Before(started) {
		return errors.New("observation gap recovery predates the opening")
	}
	evidence, err := broker.RunEvidence(writer.run, "runner-lifecycle", screenSeq)
	if err != nil {
		return err
	}
	kind := "observer_error"
	if gap.reason == ObservationSinkFailure {
		kind = "storage_pressure"
	}
	opening, err := writer.gapTransition(writer.sequence+1, evidence, kind, gap.startedAt, nil)
	if err != nil {
		return err
	}
	recovery, err := writer.gapTransition(writer.sequence+2, evidence, "storage_recovered", observedAt, &observedAt)
	if err != nil {
		return err
	}
	writer.pending = append(writer.pending, opening, recovery)
	writer.sequence += 2
	writer.gap = nil
	return nil
}

func (writer *ObservationWriter) gapTransition(sequence int64, evidence json.RawMessage, kind, at string, ended *string) (broker.ObservedTransition, error) {
	cause, err := json.Marshal(struct {
		Kind      string  `json:"kind"`
		Count     int64   `json:"gap_count"`
		StartedAt string  `json:"gap_started_at"`
		EndedAt   *string `json:"gap_ended_at"`
	}{kind, writer.gap.count, writer.gap.startedAt, ended})
	if err != nil {
		return broker.ObservedTransition{}, err
	}
	transition := broker.ObservedTransition{
		RunID: writer.run.RunID, EventSeq: sequence, Kind: "runner_degraded",
		ObservedAt: at, EvidenceJSON: evidence, CauseJSON: cause,
	}
	return transition, broker.ValidateTransition(writer.run, transition)
}

func observationWallTime(stamp string) (time.Time, error) {
	parsed, err := clock.ParseRFC3339(stamp)
	if err != nil {
		return time.Time{}, fmt.Errorf("invalid observation timestamp: %w", err)
	}
	if _, offset := parsed.Zone(); offset != 0 {
		return time.Time{}, errors.New("observation timestamp must be in UTC")
	}
	return parsed, nil
}

func (writer *ObservationWriter) Step(deadline time.Time, observedAt string) error {
	writer.mu.Lock()
	switch {
	case writer.stepping:
		writer.mu.Unlock()
		return errors.New("event writer step is already active")
	case writer.fenced || len(writer.pending) == 0:
		writer.mu.Unlock()
		return nil
	}
	front := writer.pending[0]
	writer.stepping = true
	writer.mu.Unlock()
	defer func() {
		writer.mu.Lock()
		writer.stepping = false
		writer.mu.Unlock()
	}()

	if err := writer.persist(front, deadline); err != nil {
		if !writer.conn.GetAutocommit() {
			return writer.fence(err)
		}
		if transientObservationWrite(err) {
			return writer.retry(err)
		}
		if broker.IsEventRejection(front) {
			return writer.fence(err)
		}
		if err := writer.checkOwner(deadline); err != nil {
			if transientObservationWrite(err) {
				return writer.retry(err)
			}
			return writer.fence(err)
		}
		replacement, err := writer.rejection(front, observedAt, err)
		if err != nil {
			return writer.fence(err)
		}
		writer.mu.Lock()
		writer.pending[0] = replacement
		writer.mu.Unlock()
		if err := writer.persist(replacement, deadline); err != nil {
			if writer.conn.GetAutocommit() && transientObservationWrite(err) {
				return writer.retry(err)
			}
			return writer.fence(err)
		}
	}
	writer.mu.Lock()
	writer.pending[0] = broker.ObservedTransition{}
	writer.pending = writer.pending[1:]
	writer.diagnostic = nil
	writer.mu.Unlock()
	return nil
}

func (writer *ObservationWriter) persist(transition broker.ObservedTransition, deadline time.Time) error {
	return writer.withDeadline(deadline, func() error {
		_, _, err := broker.PersistTransition(writer.conn, writer.run.Owner(), transition, broker.PersistenceLive)
		return err
	})
}

func (writer *ObservationWriter) checkOwner(deadline time.Time) error {
	return writer.withDeadline(deadline, func() error {
		_, err := broker.ValidateOwner(writer.conn, writer.run.Owner())
		return err
	})
}

func (writer *ObservationWriter) withDeadline(deadline time.Time, work func() error) error {
	return storage.WithBudget(writer.conn, deadline, func() error {
		err := work()
		if interrupted := writer.conn.GetInterrupt().Err(); errors.Is(err, sqlite3.INTERRUPT) && interrupted != nil {
			return interrupted
		}
		return err
	})
}

func (writer *ObservationWriter) rejection(front broker.ObservedTransition, observedAt string, cause error) (broker.ObservedTransition, error) {
	var fields struct {
		ScreenSeq *uint64 `json:"screen_seq"`
	}
	if err := json.Unmarshal(front.EvidenceJSON, &fields); err != nil {
		return broker.ObservedTransition{}, err
	}
	if fields.ScreenSeq == nil {
		return broker.ObservedTransition{}, errors.New("accepted event evidence requires a screen sequence")
	}
	replacement, err := broker.EventRejectedTransition(writer.run, front, *fields.ScreenSeq, cause, observedAt)
	if err != nil {
		return broker.ObservedTransition{}, err
	}
	return replacement, broker.ValidateTransition(writer.run, replacement)
}

func transientObservationWrite(err error) bool {
	if errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) {
		return true
	}
	for _, code := range [...]sqlite3.ErrorCode{sqlite3.BUSY, sqlite3.LOCKED, sqlite3.IOERR, sqlite3.FULL,
		sqlite3.CANTOPEN, sqlite3.NOMEM, sqlite3.READONLY, sqlite3.PROTOCOL} {
		if errors.Is(err, code) {
			return true
		}
	}
	return false
}

func (writer *ObservationWriter) retry(cause error) error {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	writer.diagnostic = new(broker.DiagnosticText(cause.Error()))
	return cause
}

func (writer *ObservationWriter) fence(cause error) error {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	discarded := uint64(len(writer.pending))
	if math.MaxUint64-writer.gapCount < discarded {
		panic("event writer gap count overflow")
	}
	writer.gapCount += discarded
	writer.pending = nil
	writer.fenced = true
	writer.diagnostic = new(broker.DiagnosticText("event writer fenced: " + cause.Error()))
	return cause
}

func (writer *ObservationWriter) Status() ObservationWriterStatus {
	writer.mu.Lock()
	defer writer.mu.Unlock()
	status := ObservationWriterStatus{
		PendingCount: uint64(len(writer.pending)), GapCount: writer.gapCount,
		Diagnostic: cloneObservationField(writer.diagnostic), Fenced: writer.fenced,
	}
	if writer.gap != nil {
		status.GapOpenSince = new(writer.gap.startedAt)
	}
	return status
}
