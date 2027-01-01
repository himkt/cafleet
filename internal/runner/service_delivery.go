package runner

import (
	"encoding/json"
	"errors"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
)

type deliveryEventKey struct {
	kind      broker.RuntimeEventKind
	inputID   int64
	blockerID int64
}

type deliveryEventIDs struct {
	InputID   int64 `json:"input_id"`
	BlockerID int64 `json:"blocked_by_input_id"`
}

func deliveryEventIdentity(kind broker.RuntimeEventKind, raw json.RawMessage) (deliveryEventKey, bool) {
	if kind != "input_delivery_result" && kind != "input_delivery_stalled" {
		return deliveryEventKey{}, false
	}
	var ids deliveryEventIDs
	if err := json.Unmarshal(raw, &ids); err != nil {
		return deliveryEventKey{}, false
	}
	return deliveryEventKey{kind: kind, inputID: ids.InputID, blockerID: ids.BlockerID}, true
}

func (events *serviceEvents) EnqueueDeliveryResult(result broker.UnpublishedDeliveryResult) error {
	draft, err := events.deliveryResultDraft(result)
	if err != nil {
		return err
	}
	return events.enqueueDelivery(draft)
}

func (events *serviceEvents) deliveryResultDraft(result broker.UnpublishedDeliveryResult) (TransitionDraft, error) {
	cause, err := json.Marshal(struct {
		Kind    string             `json:"kind"`
		InputID int64              `json:"input_id"`
		Stage   string             `json:"stage"`
		Cause   *deliveryEventStop `json:"cause,omitempty"`
	}{Kind: "input_delivery_result", InputID: result.InputID, Stage: result.Stage,
		Cause: deliveryStopCause(result.Cause)})
	if err != nil {
		return TransitionDraft{}, err
	}
	return events.deliveryDraft("input_delivery_result", cause)
}

type deliveryEventStop struct {
	Kind broker.StopCause `json:"kind"`
}

func deliveryStopCause(cause *broker.StopCause) *deliveryEventStop {
	if cause == nil {
		return nil
	}
	return &deliveryEventStop{Kind: *cause}
}

func (events *serviceEvents) EnqueueDeliveryStalled(inputID, blockedByInputID *int64, waitingSince time.Time) error {
	if waitingSince.IsZero() {
		return errors.New("delivery stall requires a wait start")
	}
	cause, err := json.Marshal(struct {
		Kind             string `json:"kind"`
		InputID          *int64 `json:"input_id"`
		BlockedByInputID *int64 `json:"blocked_by_input_id"`
		WaitingSince     string `json:"waiting_since"`
	}{Kind: "input_delivery_stalled", InputID: inputID, BlockedByInputID: blockedByInputID, WaitingSince: previewStamp(waitingSince)})
	if err != nil {
		return err
	}
	draft, err := events.deliveryDraft("input_delivery_stalled", cause)
	if err != nil {
		return err
	}
	return events.enqueueDelivery(draft)
}

func (events *serviceEvents) deliveryDraft(kind broker.RuntimeEventKind, cause json.RawMessage) (TransitionDraft, error) {
	evidence, err := broker.RunEvidence(events.run, "runner-lifecycle", events.latest.OutputSeq)
	if err != nil {
		return TransitionDraft{}, err
	}
	draft := TransitionDraft{
		RunID: events.run.RunID, Kind: kind, ObservedAt: previewStamp(time.Now()),
		EvidenceJSON: evidence, CauseJSON: cause,
	}
	transition, err := Materialize(draft, 1)
	if err != nil {
		return TransitionDraft{}, err
	}
	if err := broker.ValidateTransition(events.run, transition); err != nil {
		return TransitionDraft{}, err
	}
	return draft, nil
}

func (events *serviceEvents) enqueueDelivery(draft TransitionDraft) error {
	if !events.controller.started || events.sealed {
		return errors.New("delivery events require an open running event stream")
	}
	if events.writer.Status().Fenced {
		return errObservationWriterFenced
	}
	key, _ := deliveryEventIdentity(draft.Kind, draft.CauseJSON)
	for _, held := range events.delivery {
		if heldKey, ok := deliveryEventIdentity(held.Kind, held.CauseJSON); ok && heldKey == key {
			return nil
		}
	}
	if _, ok := events.writer.pendingDeliveryKeys()[key]; ok {
		return nil
	}
	if len(events.delivery) >= observationQueueCapacity {
		return errObservationWriterFull
	}
	events.delivery = append(events.delivery, draft)
	return nil
}

func (s *memberService) enqueueStoppedResults(deadline time.Time) error {
	if !s.conn.GetAutocommit() {
		return errors.New("stopped input results require an idle runner connection")
	}
	if s.events.sealed {
		return errors.New("stopped input results require an open event stream")
	}
	if err := s.input.coordinator.settleStoppedInputs(deadline); err != nil {
		return err
	}
	// A writer can commit a pending result while the read snapshot is opening.
	pending := s.events.pendingDeliveryKeys()
	var results []broker.UnpublishedDeliveryResult
	err := storage.WithBudget(s.conn, deadline, func() (err error) {
		if _, err := broker.ValidateOwner(s.conn, s.run.Owner()); err != nil {
			return err
		}
		results, err = broker.UnpublishedDeliveryResults(s.conn, s.run.RunID)
		return err
	})
	if err != nil {
		return err
	}
	var drafts []TransitionDraft
	for _, result := range results {
		key := deliveryEventKey{kind: "input_delivery_result", inputID: result.InputID}
		if _, ok := pending[key]; ok {
			continue
		}
		if result.Stage == "unknown" {
			if stage := s.input.coordinator.RetainedDeliveryStage(result.InputID); stage != "" {
				result.Stage = stage
			}
		}
		draft, err := s.events.deliveryResultDraft(result)
		if err != nil {
			return err
		}
		drafts = append(drafts, draft)
	}
	s.events.terminal = append(s.events.terminal, drafts...)
	return nil
}

func (events *serviceEvents) pendingDeliveryKeys() map[deliveryEventKey]struct{} {
	keys := events.writer.pendingDeliveryKeys()
	for _, drafts := range [][]TransitionDraft{events.drafts, events.delivery, events.terminal} {
		for _, draft := range drafts {
			if key, ok := deliveryEventIdentity(draft.Kind, draft.CauseJSON); ok {
				keys[key] = struct{}{}
			}
		}
	}
	return keys
}
