//go:build darwin || linux

package lifecycle

import (
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const PendingPaneStatus = "(pending — no pane)"

type DeletedMember struct {
	MemberID   int64  `json:"member_id"`
	PaneStatus string `json:"pane_status"`
}

type DeletedFleet struct {
	FleetID           int64           `json:"fleet_id"`
	DeregisteredCount int             `json:"deregistered_count"`
	Members           []DeletedMember `json:"members"`
}

type DeletionHost interface {
	Preflight(conn *sqlite3.Conn, fleetID int64) error
	Recover(conn *sqlite3.Conn, databaseURL string, run broker.RunRecord, placement broker.Placement, held *panelock.PaneLock, deadline time.Time) (RecoveryCompletion, error)
	Shutdown(conn *sqlite3.Conn, run broker.RunRecord, deadline time.Time) (ShutdownOutcome, error)
	ClosePane(placement broker.Placement, deadline time.Time) error
	RestoreLayout(managedPanes []string, directorPane *string) error
}

func MemberDeletionMatches(snapshot, current broker.MemberRecord) bool {
	if snapshot.MemberID != current.MemberID || snapshot.FleetID != current.FleetID ||
		snapshot.Kind != current.Kind || !sameRecoveryPlacement(&snapshot.Placement, &current.Placement) {
		return false
	}
	if snapshot.Runtime == nil || current.Runtime == nil {
		return snapshot.Runtime == current.Runtime
	}
	return stableRunIdentityEqual(snapshot.Runtime.Run, current.Runtime.Run)
}

func AcquireDeletionLayout(databaseURL string, fleetID int64, deadline time.Time,
	layoutWait time.Duration, subject string) (*panelock.LayoutLock, time.Time, error) {
	started := time.Now()
	lock, err := panelock.AcquireLayout(databaseURL, fleetID, started.Add(layoutWait))
	if err != nil {
		return nil, time.Time{}, err
	}
	if lock == nil {
		return nil, time.Time{}, fmt.Errorf("fleet %d pane layout remained busy for 60 seconds; %s was not deleted.", fleetID, subject)
	}
	return lock, deadline.Add(time.Since(started)), nil
}

func EndMember(conn *sqlite3.Conn, databaseURL string, snapshot *broker.MemberRecord,
	held *panelock.PaneLock, layout *panelock.LayoutLock, deletionHost DeletionHost, deadline time.Time,
	scope func(*sqlite3.Conn) error) (paneStatus string, warning string, err error) {
	if snapshot == nil || snapshot.Placement.MuxPaneID == nil || snapshot.Placement.MuxWindowID == nil ||
		held == nil || layout == nil || scope == nil {
		return "", "", errors.New("member deletion requires a placed member, pane and layout locks, and scope")
	}
	if snapshot.Kind != "member" {
		return "", "", errors.New("cannot deregister the root Director; use 'cafleet fleet delete' instead")
	}
	placement := snapshot.Placement
	pane := *placement.MuxPaneID
	var database storage.Identity
	err = withDeletionBudget(conn, deadline, func() error {
		var err error
		database, err = deletionDatabase(conn, databaseURL)
		if err != nil {
			return err
		}
		if err := revalidateDeletionMember(conn, *snapshot, "before cleanup"); err != nil {
			return err
		}
		if err := scope(conn); err != nil {
			return err
		}
		if err := held.ValidateBinding(databaseURL, InputLockTarget(placement)); err != nil {
			return err
		}
		if snapshot.Runtime != nil {
			run, err := endMemberRuntime(conn, databaseURL, *snapshot, held, deletionHost, deadline, scope)
			if err != nil {
				return err
			}
			snapshot.Runtime.Run = run
		}
		if err := revalidateDeletionMember(conn, *snapshot, "before pane close"); err != nil {
			return err
		}
		if err := scope(conn); err != nil {
			return err
		}
		if err := verifyDeletionDatabase(conn, database); err != nil {
			return err
		}
		return held.ValidateBinding(databaseURL, InputLockTarget(placement))
	})
	if err != nil {
		return "", "", err
	}
	if err := checkRecoveryDeadline(time.Now(), deadline); err != nil {
		return "", "", err
	}
	if err := deletionHost.ClosePane(placement, deadline); err != nil {
		return "", "", fmt.Errorf("pane %s could not be closed: %s. Verify with 'cafleet doctor'.",
			pane, strings.TrimRight(err.Error(), "."))
	}
	paneStatus = pane + " (killed)"
	// Persist a confirmed close even when the pane operation consumed the original budget.
	completion := time.Now().Add(time.Second)
	if deadline.After(completion) {
		completion = deadline
	}
	err = withDeletionBudget(conn, completion, func() error {
		return launchTransaction(conn, func() error {
			if err := verifyDeletionDatabase(conn, database); err != nil {
				return err
			}
			if err := revalidateDeletionMember(conn, *snapshot, "after pane close"); err != nil {
				return err
			}
			changed, err := broker.DeregisterMemberRows(conn, snapshot.MemberID)
			if err != nil {
				return err
			}
			if !changed {
				return errors.New("input-locked member was no longer active")
			}
			return database.CheckFile(conn)
		})
	})
	if err != nil {
		return paneStatus, "", fmt.Errorf("pane %s was closed, but deregister failed: %w", pane, err)
	}
	if err := restoreDeletionWindow(conn, snapshot.FleetID, placement, deletionHost); err != nil {
		warning = fmt.Sprintf("Member %d was deregistered. Layout restoration failed for window %s: %s",
			snapshot.MemberID, *placement.MuxWindowID, err)
	}
	return paneStatus, warning, nil
}

func endMemberRuntime(conn *sqlite3.Conn, databaseURL string, snapshot broker.MemberRecord, held *panelock.PaneLock,
	deletionHost DeletionHost, deadline time.Time, scope func(*sqlite3.Conn) error) (broker.RunRecord, error) {
	expected := snapshot.Runtime.Run
	if !terminalRecoveryStatus(expected.Status) {
		process, err := host.InspectProcess(int(expected.OwnerPID))
		if err != nil {
			return broker.RunRecord{}, err
		}
		if process != nil && !process.Zombie && process.Identity.StartIdentity == expected.OwnerStartIdentity {
			if err := conn.GetInterrupt().Err(); err != nil {
				return broker.RunRecord{}, err
			}
			outcome, err := deletionHost.Shutdown(conn, expected, deadline)
			if err != nil {
				return broker.RunRecord{}, err
			}
			if outcome.CleanupState != "complete" {
				return broker.RunRecord{}, fmt.Errorf("member %d child cleanup remains unconfirmed: %s; inspect with cafleet doctor",
					snapshot.MemberID, strings.Join(outcome.Diagnostics, "; "))
			}
		}
	}
	if err := scope(conn); err != nil {
		return broker.RunRecord{}, err
	}
	if err := revalidateDeletionMember(conn, snapshot, "during cleanup"); err != nil {
		return broker.RunRecord{}, err
	}
	current, err := broker.GetRun(conn, expected.RunID)
	if err != nil {
		return broker.RunRecord{}, err
	}
	if !stableRunIdentityEqual(expected, current) {
		return broker.RunRecord{}, errors.New("member runtime ownership changed during cleanup")
	}
	if err := checkRecoveryDeadline(time.Now(), deadline); err != nil {
		return broker.RunRecord{}, err
	}
	result, err := deletionHost.Recover(conn, databaseURL, current, snapshot.Placement, held, deadline)
	if err != nil {
		return broker.RunRecord{}, err
	}
	if err := ValidateRecoveryCompletion(expected, result); err != nil {
		return broker.RunRecord{}, err
	}
	if result.Report.Outcome != Recovered {
		return broker.RunRecord{}, errors.New("member recovery remains incomplete; inspect with cafleet doctor")
	}
	return result.Run, nil
}

func revalidateDeletionMember(conn *sqlite3.Conn, snapshot broker.MemberRecord, stage string) error {
	current, err := broker.ActiveMember(conn, snapshot.MemberID)
	if err != nil {
		return err
	}
	if !MemberDeletionMatches(snapshot, current) {
		return fmt.Errorf("member placement or runtime ownership changed %s", stage)
	}
	return nil
}

func restoreDeletionWindow(conn *sqlite3.Conn, fleetID int64, placement broker.Placement, deletionHost DeletionHost) error {
	members, err := broker.ListMembers(conn, fleetID)
	if err != nil {
		return err
	}
	var survivors []string
	var director *string
	for _, member := range members {
		survivor := member.Placement
		if survivor.MuxPaneID == nil || survivor.WindowOrdinal != placement.WindowOrdinal {
			continue
		}
		if !sameRecoveryValue(survivor.MuxWindowID, placement.MuxWindowID) ||
			survivor.MuxSession != placement.MuxSession || survivor.MuxServer != placement.MuxServer ||
			survivor.Backend != placement.Backend {
			return fmt.Errorf("surviving pane %s has a different registered window or multiplexer", *survivor.MuxPaneID)
		}
		if member.Kind == "director" {
			director = survivor.MuxPaneID
		}
		survivors = append(survivors, *survivor.MuxPaneID)
	}
	return deletionHost.RestoreLayout(survivors, director)
}

func deletionDatabase(conn *sqlite3.Conn, databaseURL string) (storage.Identity, error) {
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		return storage.Identity{}, err
	}
	path, ok := strings.CutPrefix(databaseURL, "sqlite:///")
	if !ok || path == "" {
		return storage.Identity{}, errors.New("deletion requires a selected SQLite database path")
	}
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return storage.Identity{}, err
	}
	resolved, err = filepath.Abs(resolved)
	if err != nil {
		return storage.Identity{}, err
	}
	if resolved != identity.CanonicalPath() {
		return storage.Identity{}, errors.New("deletion database identity changed")
	}
	return identity, nil
}

func verifyDeletionDatabase(conn *sqlite3.Conn, expected storage.Identity) error {
	current, err := storage.ReadIdentity(conn)
	if err != nil {
		return err
	}
	if !expected.Same(current) {
		return errors.New("deletion database identity changed")
	}
	return nil
}

func withDeletionBudget(conn *sqlite3.Conn, deadline time.Time, work func() error) error {
	err := storage.WithBudget(conn, deadline, work)
	if errors.Is(err, context.DeadlineExceeded) {
		return errRecoveryDeadline
	}
	return err
}
