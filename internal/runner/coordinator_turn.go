package runner

import (
	"errors"
	"reflect"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
)

type coordinatorReconciliation struct {
	request  control.InputRequest
	input    broker.InputOperation
	deadline time.Time
}

func (c *InputCoordinator) TurnState() InputTurnState {
	state := InputTurnState{
		CanStagePreview: c.CanStagePreview(),
		DeferredWork:    len(c.queue) > 0,
		Reconciliation:  c.reconciliation != nil,
	}
	if a := c.active; a != nil {
		cutoff, _ := a.boundary()
		if a.deferred() {
			state.DeferredWork = true
			state.DeferredClosing = !a.closeBy.IsZero()
			state.FinalizingDeferred = (a.stop != "" && !state.DeferredClosing) || a.accepted
			state.DeferredWriting = a.stage != "" && !a.verification
			state.DeferredDeadline = &cutoff
			state.DeferredDrainDeadline = &cutoff
		} else {
			state.ComposerDrainDeadline = &cutoff
			if !a.closeBy.IsZero() {
				state.ComposerDrainDeadline = new(c.options.Now())
			}
		}
	}
	return state
}

func (a *coordinatorAttempt) boundary() (time.Time, broker.StopCause) {
	if !a.closeBy.IsZero() {
		return a.closeBy, a.stop
	}
	if a.verification {
		return a.verifyBy, "submit_unconfirmed"
	}
	if a.settleUntil.IsZero() {
		return a.expires.Add(-coordinatorPasteCloseReserve), "deadline_expired"
	}
	margin := a.expires.Add(-(coordinatorConfirmWindow + coordinatorSubmitMargin))
	comparison := a.settleUntil.Add(coordinatorComparisonWindow)
	if !comparison.After(margin) {
		if a.submission.draftObstacle != "" {
			return comparison, a.submission.draftObstacle
		}
		return comparison, "composer_unreadable"
	}
	if a.submitArmed {
		// An armed Enter may start at the margin despite the transport's exclusive deadline.
		margin = margin.Add(time.Nanosecond)
	}
	return margin, "deadline_expired"
}

func (c *InputCoordinator) CanEnterPreview() bool {
	if c.active != nil || c.permission != nil || c.reconciliation != nil || c.closing || c.deferredFailure || c.deliveryResult != nil {
		return false
	}
	var blocked bool
	err := c.withBudget(c.options.Now().Add(2*time.Millisecond), func() error {
		var err error
		blocked, err = broker.HasUnresolvedOrdinaryAttempt(c.conn, c.options.Run.RunID)
		return err
	})
	if err != nil && !isTransientTurnStorage(err) {
		c.previewReadError, c.deferredFailure = err, true
	}
	return err == nil && !blocked
}

func (c *InputCoordinator) HousekeepQueue(deadline time.Time) error {
	if c.previewReadError != nil {
		return c.previewReadError
	}
	if err := c.FlushDeliveryResult(); err != nil {
		return err
	}
	if a := c.active; a != nil && !a.deferred() && a.closeBy.IsZero() && (a.stop != "" || a.accepted) {
		if _, err := c.PendingAttemptFailed(deadline, nil); err != nil {
			return err
		}
	}
	if len(c.queue) == 0 {
		return nil
	}
	return c.withBudget(deadline, func() error {
		if err := c.checkOwner(); err != nil {
			return err
		}
		for i := 0; i < len(c.queue); {
			head := c.queue[i]
			current, err := broker.GetInput(c.conn, head.receipt.InputID)
			if err != nil {
				return err
			}
			if !sameCoordinatorInput(current, head.receipt) {
				c.deferredFailure = true
				return errors.New("queued input identity changed")
			}
			if current.State == "settled" {
				copy(c.queue[i:], c.queue[i+1:])
				c.queue[len(c.queue)-1] = coordinatorInput{}
				c.queue = c.queue[:len(c.queue)-1]
				continue
			}
			if !reflect.DeepEqual(head.receipt, current) {
				c.deferredFailure = true
				return errors.New("queued receipt changed outside the coordinator")
			}
			i++
		}
		return nil
	})
}

func (c *InputCoordinator) DeferredPreflight(deadline time.Time) (bool, error) {
	a := c.active
	if a == nil || !a.deferred() {
		return c.closing || c.deferredFailure || c.reconciliation != nil || c.deliveryResult != nil, nil
	}
	cutoff, cause := a.boundary()
	if !a.closeBy.IsZero() {
		if c.options.Now().Before(cutoff) && c.pasteCloseSafe(a) {
			return false, nil
		}
		a.closeBy = time.Time{}
	} else if a.stop == "" && !a.accepted {
		if c.options.Now().Before(cutoff) {
			return false, nil
		}
		a.stop = cause
		if c.preparePasteClose(a) {
			return false, nil
		}
	}
	return true, c.withBudget(deadline, func() error {
		if err := c.checkOwner(); err != nil {
			return err
		}
		_, err := c.finishInput(deadline)
		return err
	})
}

func (c *InputCoordinator) DeferredTransportFailed() {
	if a := c.active; a != nil && a.deferred() && !a.accepted {
		a.closeBy = time.Time{}
		a.stop = "write_failed"
		if a.verification {
			a.stop = "submit_unconfirmed"
		}
	}
}

func (c *InputCoordinator) DeferredFailed() bool { return c.deferredFailure }

func (c *InputCoordinator) PendingAttemptFailed(deadline time.Time, cause error) (reply *control.InputReply, err error) {
	if c.permission != nil {
		reply, err = c.advancePermission(CoordinatorTurn{}, deadline)
		if reply != nil && err == nil {
			return reply, nil
		}
		return nil, errors.Join(cause, err)
	}
	a := c.active
	if a == nil || a.deferred() {
		return nil, cause
	}
	a.closeBy = time.Time{}
	cutoff, expiredCause := a.boundary()
	if a.stop == "" && !a.accepted {
		a.stop = "write_failed"
		if !c.options.Now().Before(cutoff) {
			a.stop = expiredCause
		}
	}
	if !c.options.Now().Before(deadline) {
		deadline = c.options.Now().Add(time.Second)
	}
	err = c.withBudget(deadline, func() error {
		if err := c.checkOwner(); err != nil {
			return err
		}
		var err error
		reply, err = c.finishInput(deadline)
		return err
	})
	if err == nil && (a.accepted || a.stop == "submit_unconfirmed" || a.stage == "") {
		return reply, nil
	}
	return reply, errors.Join(cause, err)
}

func (c *InputCoordinator) ContinueReconciliation(deadline time.Time) (reply *control.InputReply, err error) {
	pending := c.reconciliation
	if pending == nil {
		return nil, errors.New("no pending input reconciliation")
	}
	deadline = earlierCoordinatorDeadline(deadline, pending.deadline)
	err = c.withBudget(deadline, func() error {
		var err error
		reply, err = c.receiptOperation(pending.request, deadline, pending)
		return err
	})
	if reply != nil || err != nil {
		c.reconciliation = nil
	}
	return reply, err
}

func (c *InputCoordinator) FinishPendingAttempt() {
	if c.permission != nil || c.active != nil && !c.active.deferred() {
		_, _ = c.PendingAttemptFailed(c.options.Now().Add(time.Second), errors.New("pending control input ended"))
	}
}

func (c *InputCoordinator) GateShutdown() {
	c.closing = true
	c.reconciliation = nil
}

func (c *InputCoordinator) settleStoppedInputs(deadline time.Time) error {
	if c.permission != nil {
		_, _ = c.advancePermission(CoordinatorTurn{}, deadline)
	}
	if c.active == nil && len(c.queue) == 0 {
		return nil
	}
	return c.withBudget(deadline, func() error {
		if err := c.checkOwner(); err != nil {
			return err
		}
		if a := c.active; a != nil {
			if a.stop == "" && !a.accepted {
				a.stop = "runner_stopped"
				if a.verification {
					a.stop = "submit_unconfirmed"
				}
			}
			if _, err := c.finishInput(deadline); err != nil {
				return err
			}
		}
		for len(c.queue) > 0 {
			head := c.queue[0]
			change := broker.DeferredChange{Kind: broker.DeferredSettle, Reason: "runner_stopped"}
			if _, err := change.Apply(c.conn, c.options.Run.Owner(), head.receipt); err != nil {
				return err
			}
			c.popQueue()
		}
		return nil
	})
}
