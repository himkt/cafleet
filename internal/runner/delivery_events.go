package runner

import (
	"errors"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
)

const defaultDeliveryStallBound = 180 * time.Second

type retainedDeliveryStage struct {
	inputID int64
	stage   string
}

type deliveryWait struct {
	inputID   int64
	since     time.Time
	published bool
}

func (wait *deliveryWait) update(inputID int64, now time.Time) {
	if wait.inputID != inputID {
		*wait = deliveryWait{inputID: inputID}
	}
	if wait.since.IsZero() {
		wait.since = now
	}
}

func (c *InputCoordinator) TrackDeliveryWait(health control.ObservationHealth, deadline time.Time) error {
	if c.closing || c.deferredFailure || c.options.EnqueueDeliveryStalled == nil {
		return nil
	}
	if len(c.queue) == 0 {
		c.deliveryHead, c.deliveryBlocker = deliveryWait{}, deliveryWait{}
		return nil
	}
	var blocker *int64
	err := c.withBudget(deadline, func() error {
		var err error
		blocker, err = broker.FirstUncertainOrdinaryInput(c.conn, c.options.Run.RunID)
		return err
	})
	if isTransientTurnStorage(err) {
		return nil
	}
	if err != nil {
		return err
	}
	now := c.options.Now()
	head := &c.queue[0]
	if head.tooSmallAtResize != nil && *head.tooSmallAtResize != c.options.Transport.ResizeGeneration() {
		head.tooSmallAtResize = nil
	}
	c.deliveryHead.update(head.receipt.InputID, now)
	if blocker != nil || head.tooSmallAtResize != nil || deliveryHeadPaused(health) {
		c.deliveryHead = deliveryWait{inputID: head.receipt.InputID}
	}
	if blocker != nil {
		c.deliveryBlocker.update(*blocker, now)
		return c.publishDeliveryStall(&c.deliveryBlocker, true, now)
	}
	c.deliveryBlocker = deliveryWait{}
	return c.publishDeliveryStall(&c.deliveryHead, false, now)
}

func deliveryHeadPaused(health control.ObservationHealth) bool {
	return health.Visibility == "visible" || health.Visibility == "obscured" ||
		health.Eligibility == "hold:candidate" || health.Eligibility == "hold:interaction" ||
		health.Eligibility == "hold:geometry" || health.Geometry != nil && health.Geometry.BelowMinimum
}

func (c *InputCoordinator) publishDeliveryStall(wait *deliveryWait, blocked bool, now time.Time) error {
	if c.deliveryResult != nil || wait.since.IsZero() || wait.published || now.Sub(wait.since) < c.options.DeliveryStallBound {
		return nil
	}
	id := wait.inputID
	head, blocker := &id, (*int64)(nil)
	if blocked {
		head, blocker = nil, head
	}
	if err := c.options.EnqueueDeliveryStalled(head, blocker, now.Add(wait.since.Sub(now))); err != nil {
		return err
	}
	wait.published = true
	return nil
}

func (c *InputCoordinator) RetainedDeliveryStage(inputID int64) string {
	if c.deliveryResult != nil && c.deliveryResult.InputID == inputID {
		return c.deliveryResult.Stage
	}
	if c.deliveryStage.inputID == inputID {
		return c.deliveryStage.stage
	}
	if c.active != nil && c.active.input.receipt.InputID == inputID {
		return c.active.stage
	}
	return ""
}

func (c *InputCoordinator) queueDeliveryResult(input broker.InputOperation, proposedStage string) error {
	status, stage, err := input.FirstDelivery(proposedStage)
	if err != nil || status == "" {
		return err
	}
	if input.StopCause != nil {
		c.deliveryStage = retainedDeliveryStage{inputID: input.InputID, stage: stage}
	}
	if c.closing || c.options.EnqueueDeliveryResult == nil {
		return nil
	}
	if c.deliveryResult != nil {
		return errors.New("new input result overlaps a retained delivery result")
	}
	c.deliveryResult = &broker.UnpublishedDeliveryResult{
		InputID: input.InputID, Stage: stage, Cause: input.StopCause,
	}
	err = c.FlushDeliveryResult()
	if errors.Is(err, errObservationWriterFull) {
		return nil
	}
	return err
}

func (c *InputCoordinator) FlushDeliveryResult() error {
	if c.closing || c.deliveryResult == nil {
		return nil
	}
	if c.deliveryResultError != nil {
		return c.deliveryResultError
	}
	if err := c.options.EnqueueDeliveryResult(*c.deliveryResult); err != nil {
		if !errors.Is(err, errObservationWriterFull) {
			c.deliveryResultError, c.deferredFailure = err, true
		}
		return err
	}
	c.deliveryResult = nil
	return nil
}
