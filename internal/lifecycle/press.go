package lifecycle

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	pressLockReserve = time.Second
	pressLockRetry   = 50 * time.Millisecond
)

var errPressDeadline = errors.New("operation exceeded its deadline")

type KeyAcknowledgment struct {
	MemberID int64
	PaneID   string
	Keys     []string
}

type pressMux interface {
	CheckKeyTarget(pane string, placement broker.Placement, deadline time.Time) error
	SendKeys(pane string, keys mux.PressKeys, deadline time.Time) error
}

func PressMember(conn *sqlite3.Conn, databaseURL string, memberID int64, keys mux.PressKeys, deadline time.Time) (KeyAcknowledgment, error) {
	if !time.Now().Before(deadline) {
		return KeyAcknowledgment{}, pressEffectError(memberID, errPressDeadline, false)
	}
	var member broker.MemberRecord
	var target Multiplexer
	err := storage.WithBudget(conn, deadline, func() error {
		var err error
		member, err = broker.ActiveMember(conn, memberID)
		if err != nil {
			return err
		}
		target, err = MuxForFleet(conn, member.FleetID, &deadline)
		return err
	})
	if err != nil {
		return KeyAcknowledgment{}, pressEffectError(memberID, err, false)
	}
	return pressMemberWithMux(conn, databaseURL, member, keys, deadline, target, time.Now)
}

func pressMemberWithMux(conn *sqlite3.Conn, databaseURL string, member broker.MemberRecord, keys mux.PressKeys, deadline time.Time, target pressMux, now func() time.Time) (KeyAcknowledgment, error) {
	memberID := member.MemberID
	if member.Kind == "director" {
		return KeyAcknowledgment{}, pressEffectError(memberID, errors.New("cannot press keys in the Director's own pane"), false)
	}
	placement := member.Placement
	if placement.MuxPaneID == nil {
		cause := fmt.Errorf("member %d has no pane yet (pending placement) — nothing to press.", memberID)
		return KeyAcknowledgment{}, pressEffectError(memberID, cause, false)
	}
	canonical := keys.Canonical()
	if len(canonical) == 0 {
		return KeyAcknowledgment{}, pressEffectError(memberID, errors.New("press requires between 1 and 64 keys"), false)
	}
	if !now().Before(deadline) {
		return KeyAcknowledgment{}, pressEffectError(memberID, errPressDeadline, false)
	}
	pane := *placement.MuxPaneID
	lockTarget := panelock.Target{Backend: placement.Backend, MuxSession: placement.MuxSession, MuxPaneID: &pane}
	started := false
	err := host.WithDeferredTermination(func() error {
		lock, err := acquirePressLock(conn.GetInterrupt(), databaseURL, lockTarget, deadline.Add(-pressLockReserve), now)
		if err != nil {
			return fmt.Errorf("member %d pane input: %w", memberID, err)
		}
		if lock == nil {
			return fmt.Errorf("member %d's pane input remained busy", memberID)
		}
		defer lock.Close()
		if err := validatePressPlacement(conn, member, deadline, true); err != nil {
			return err
		}
		if !now().Before(deadline) {
			return errPressDeadline
		}
		if err := target.CheckKeyTarget(pane, placement, deadline); err != nil {
			return err
		}
		if !now().Before(deadline) {
			return errPressDeadline
		}
		if err := validatePressPlacement(conn, member, deadline, false); err != nil {
			return err
		}
		if err := lock.ValidateBinding(databaseURL, lockTarget); err != nil {
			return err
		}
		if !now().Before(deadline) {
			return errPressDeadline
		}
		if err := target.SendKeys(pane, keys, deadline); err != nil {
			var failure *mux.Error
			started = errors.As(err, &failure) && failure.SubmissionStarted
			return err
		}
		return nil
	})
	if err != nil {
		return KeyAcknowledgment{}, pressEffectError(memberID, err, started)
	}
	return KeyAcknowledgment{MemberID: memberID, PaneID: pane, Keys: canonical}, nil
}

func acquirePressLock(ctx context.Context, databaseURL string, target panelock.Target, until time.Time, now func() time.Time) (*panelock.PaneLock, error) {
	for now().Before(until) && time.Now().Before(until) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		lock, err := panelock.TryAcquirePane(databaseURL, target)
		if lock != nil || err != nil {
			return lock, err
		}
		if remaining := time.Until(until); remaining > 0 {
			time.Sleep(min(remaining, pressLockRetry))
		}
	}
	return nil, nil
}

func validatePressPlacement(conn *sqlite3.Conn, member broker.MemberRecord, deadline time.Time, acquiring bool) error {
	return storage.WithBudget(conn, deadline, func() error {
		if acquiring {
			current, err := broker.GetMember(conn, member.MemberID, member.FleetID)
			if err != nil {
				return err
			}
			if current == nil {
				return fmt.Errorf("Member %d not found", member.MemberID)
			}
			if !samePressPlacement(current.Placement, member.Placement) {
				return fmt.Errorf("member %d placement changed while acquiring pane input", member.MemberID)
			}
			return nil
		}
		current, err := broker.ActiveMember(conn, member.MemberID)
		if err != nil {
			return err
		}
		if current.FleetID != member.FleetID || current.Kind != member.Kind || !samePressPlacement(current.Placement, member.Placement) {
			return fmt.Errorf("member %d placement changed before key dispatch", member.MemberID)
		}
		return nil
	})
}

func samePressPlacement(a, b broker.Placement) bool {
	if !samePressPlacementField(a.MuxWindowID, b.MuxWindowID) || !samePressPlacementField(a.MuxWindowName, b.MuxWindowName) || !samePressPlacementField(a.MuxPaneID, b.MuxPaneID) {
		return false
	}
	a.MuxWindowID, a.MuxWindowName, a.MuxPaneID = b.MuxWindowID, b.MuxWindowName, b.MuxPaneID
	return a == b
}

func samePressPlacementField(a, b *string) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}

func pressEffectError(memberID int64, cause error, started bool) error {
	if errors.Is(cause, context.DeadlineExceeded) {
		cause = errPressDeadline
	}
	if started {
		return fmt.Errorf("%w\nkey delivery to member %d is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry.", cause, memberID)
	}
	return fmt.Errorf("%w\nkeys were not dispatched to member %d.", cause, memberID)
}
