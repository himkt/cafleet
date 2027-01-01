//go:build darwin || linux

package lifecycle

import (
	"cmp"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type fleetDeletionTarget struct {
	path   string
	member broker.MemberRecord
}

func DeleteFleetWithHost(conn *sqlite3.Conn, databaseURL string, fleetID int64, deadline time.Time,
	layoutWait time.Duration, deletionHost DeletionHost) (result DeletedFleet, warnings []string, err error) {
	err = host.WithDeferredTermination(func() error {
		var err error
		result, warnings, err = deleteFleetGuarded(conn, databaseURL, fleetID, deadline, layoutWait, deletionHost)
		return err
	})
	return result, warnings, err
}

func deleteFleetGuarded(conn *sqlite3.Conn, databaseURL string, fleetID int64, deadline time.Time,
	layoutWait time.Duration, deletionHost DeletionHost) (_ DeletedFleet, warnings []string, err error) {
	empty := DeletedFleet{FleetID: fleetID, Members: []DeletedMember{}}
	var fleet broker.Fleet
	var database storage.Identity
	if err := withDeletionBudget(conn, deadline, func() error {
		var err error
		fleet, err = broker.RequireFleet(conn, fleetID)
		if err != nil || fleet.DeletedAt != nil {
			return err
		}
		database, err = deletionDatabase(conn, databaseURL)
		return err
	}); err != nil {
		return DeletedFleet{}, nil, err
	}
	if fleet.DeletedAt != nil {
		return empty, nil, nil
	}
	targets, locks, err := lockFleetDeletionTargets(conn, databaseURL, fleetID, deadline)
	if err != nil {
		return DeletedFleet{}, nil, err
	}
	defer func() { err = errors.Join(err, closeDeletionLocks(locks)) }()
	layout, deadline, err := AcquireDeletionLayout(databaseURL, fleetID, deadline, layoutWait, "fleet")
	if err != nil {
		return DeletedFleet{}, nil, err
	}
	defer func() { err = errors.Join(err, layout.Close()) }()

	remaining := slices.Clone(targets)
	scope := func(conn *sqlite3.Conn) error {
		if err := verifyDeletionDatabase(conn, database); err != nil {
			return err
		}
		current, err := fleetDeletionTargets(conn, databaseURL, fleetID)
		if err != nil {
			return err
		}
		if !sameFleetDeletionTargets(current, remaining, false) {
			return fmt.Errorf("fleet %d placement or runtime ownership changed during cleanup; fleet was not deleted.", fleetID)
		}
		return nil
	}
	hasPlacedWorkers := slices.ContainsFunc(targets, func(target fleetDeletionTarget) bool {
		return target.member.Kind == "member"
	})
	if hasPlacedWorkers {
		if err := withDeletionBudget(conn, deadline, func() error {
			if err := scope(conn); err != nil {
				return err
			}
			return deletionHost.Preflight(conn, fleetID)
		}); err != nil {
			return DeletedFleet{}, nil, err
		}
	}
	ended := make([]DeletedMember, 0, len(targets))
	for _, target := range targets {
		member := target.member
		if member.Kind == "director" {
			continue
		}
		pane, warning, err := EndMember(conn, databaseURL, &member, locks[target.path], layout, deletionHost, deadline, scope)
		if err != nil {
			return DeletedFleet{}, warnings, memberNotEnded(fleetID, member.MemberID, err, ended)
		}
		if warning != "" {
			warnings = append(warnings, warning)
		}
		ended = append(ended, DeletedMember{MemberID: member.MemberID, PaneStatus: pane})
		remaining = slices.DeleteFunc(remaining, func(target fleetDeletionTarget) bool {
			return target.member.MemberID == member.MemberID
		})
	}
	count, retired, pending, err := finalizeFleetDeletion(conn, fleetID, deadline, database, scope)
	if err != nil {
		return DeletedFleet{}, warnings, err
	}
	if retired != nil {
		warnings = append(warnings, fmt.Sprintf("Director message %d: preview delivery uncertain after fleet deletion", *retired))
	}
	members := append(ended, pending...)
	slices.SortFunc(members, func(a, b DeletedMember) int { return cmp.Compare(a.MemberID, b.MemberID) })
	return DeletedFleet{FleetID: fleetID, DeregisteredCount: count + len(ended), Members: members}, warnings, nil
}

func finalizeFleetDeletion(conn *sqlite3.Conn, fleetID int64, deadline time.Time, database storage.Identity, scope func(*sqlite3.Conn) error) (
	count int, retired *int64, pending []DeletedMember, err error) {
	err = withDeletionBudget(conn, deadline, func() error {
		return launchTransaction(conn, func() error {
			if err := scope(conn); err != nil {
				return err
			}
			fleet, err := broker.RequireFleet(conn, fleetID)
			if err != nil || fleet.DeletedAt != nil {
				return err
			}
			members, err := broker.ListMembers(conn, fleetID)
			if err != nil {
				return err
			}
			for _, member := range members {
				if member.Kind == "member" && member.Placement.MuxPaneID == nil {
					pending = append(pending, DeletedMember{MemberID: member.MemberID, PaneStatus: PendingPaneStatus})
				}
			}
			count, retired, err = broker.DeleteFleetRows(conn, fleetID)
			if err != nil {
				return err
			}
			return database.CheckFile(conn)
		})
	})
	return count, retired, pending, err
}

func fleetDeletionTargets(conn *sqlite3.Conn, databaseURL string, fleetID int64) (_ []fleetDeletionTarget, err error) {
	if conn.GetAutocommit() {
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
	}
	fleet, err := broker.RequireFleet(conn, fleetID)
	if err != nil || fleet.DeletedAt != nil {
		return nil, err
	}
	members, err := broker.ListMembers(conn, fleetID)
	if err != nil {
		return nil, err
	}
	var targets []fleetDeletionTarget
	for _, member := range members {
		if member.Placement.MuxPaneID == nil {
			continue
		}
		path, err := panelock.LockPath(databaseURL, InputLockTarget(member.Placement))
		if err != nil {
			return nil, fmt.Errorf("member %d pane input: %w", member.MemberID, err)
		}
		member.Runtime, err = broker.MemberRuntime(conn, member.MemberID)
		if err != nil {
			return nil, err
		}
		targets = append(targets, fleetDeletionTarget{path: path, member: member})
	}
	slices.SortFunc(targets, func(a, b fleetDeletionTarget) int {
		if order := cmp.Compare(a.path, b.path); order != 0 {
			return order
		}
		return cmp.Compare(a.member.MemberID, b.member.MemberID)
	})
	return targets, nil
}

func sameFleetDeletionTargets(current, expected []fleetDeletionTarget, includeRuntime bool) bool {
	return slices.EqualFunc(current, expected, func(a, b fleetDeletionTarget) bool {
		if a.path != b.path || a.member.MemberID != b.member.MemberID {
			return false
		}
		if includeRuntime {
			return MemberDeletionMatches(a.member, b.member)
		}
		return sameRecoveryPlacement(&a.member.Placement, &b.member.Placement)
	})
}

func lockFleetDeletionTargets(conn *sqlite3.Conn, databaseURL string, fleetID int64, deadline time.Time) (
	[]fleetDeletionTarget, map[string]*panelock.PaneLock, error) {
	load := func() (targets []fleetDeletionTarget, err error) {
		err = withDeletionBudget(conn, deadline, func() error {
			var err error
			targets, err = fleetDeletionTargets(conn, databaseURL, fleetID)
			return err
		})
		return targets, err
	}
	for {
		snapshot, err := load()
		if err != nil {
			return nil, nil, err
		}
		locks, err := lockDeletionPanes(databaseURL, fleetID, snapshot, deadline)
		if err != nil {
			return nil, nil, err
		}
		current, err := load()
		if err == nil && sameFleetDeletionTargets(current, snapshot, true) {
			return current, locks, nil
		}
		if err := errors.Join(err, closeDeletionLocks(locks)); err != nil {
			return nil, nil, err
		}
		remaining := time.Until(deadline)
		if remaining <= 0 {
			return nil, nil, errRecoveryDeadline
		}
		time.Sleep(min(remaining, 50*time.Millisecond))
	}
}

func lockDeletionPanes(databaseURL string, fleetID int64, targets []fleetDeletionTarget, deadline time.Time) (
	_ map[string]*panelock.PaneLock, err error) {
	locks := make(map[string]*panelock.PaneLock, len(targets))
	defer func() {
		if err != nil {
			err = errors.Join(err, closeDeletionLocks(locks))
		}
	}()
	for _, target := range targets {
		if _, held := locks[target.path]; held {
			continue
		}
		if err := checkRecoveryDeadline(time.Now(), deadline); err != nil {
			return nil, err
		}
		lock, err := panelock.AcquirePane(databaseURL, InputLockTarget(target.member.Placement), deadline)
		if err != nil {
			return nil, fmt.Errorf("member %d pane input: %w", target.member.MemberID, err)
		}
		if lock == nil {
			return nil, fmt.Errorf("fleet %d pane input remained busy for 5 seconds at member %d; fleet was not deleted.",
				fleetID, target.member.MemberID)
		}
		locks[target.path] = lock
	}
	return locks, nil
}

func closeDeletionLocks(locks map[string]*panelock.PaneLock) error {
	var result error
	for _, lock := range locks {
		result = errors.Join(result, lock.Close())
	}
	return result
}

func memberNotEnded(fleetID, memberID int64, cause error, ended []DeletedMember) error {
	ids := make([]string, len(ended))
	for i, member := range ended {
		ids[i] = strconv.FormatInt(member.MemberID, 10)
	}
	previous := "none"
	if len(ids) != 0 {
		previous = strings.Join(ids, ", ")
	}
	return fmt.Errorf("fleet %d was not deleted: member %d: %s. Members already deleted: %s.",
		fleetID, memberID, strings.TrimRight(cause.Error(), "."), previous)
}
