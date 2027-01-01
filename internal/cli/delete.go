package cli

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	fleetDelete  = "cafleet fleet delete"
	memberDelete = "cafleet member delete"
)

var memberDeleteCommand = brokerReadCommand(memberDelete, memberID,
	"Tear down a member's pane (when one exists) and deregister it", "The member to delete", parseBrokerID, runMemberDelete)

var fleetDeleteCommand = commandSpec{
	usage: fleetDelete + " [OPTIONS] " + brokerFleetID, options: []string{"--json"},
	help: "End a fleet's ordinary members, then deregister the fleet\n\nUsage: " + fleetDelete + " [OPTIONS] " + brokerFleetID +
		"\n\nArguments:\n  <FLEET_ID>  \n\nOptions:\n" + brokerDatabaseHelp + "      --json                \n" + brokerHelpOption,
	run:      runFleetDelete,
	validate: validateBrokerArguments(fleetDelete, brokerFleetID, parseBrokerID),
}

func runFleetDelete(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, fleetDelete, brokerFleetID)
	if err != nil {
		return err
	}
	return withDeleteDatabase(ctx, func(conn *sqlite3.Conn, databaseURL string, deadline time.Time) error {
		result, warnings, err := lifecycle.DeleteFleet(conn, databaseURL, parsed.positionID, deadline)
		for _, warning := range warnings {
			fmt.Fprintln(ctx.stderr, warning)
		}
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			return writeBrokerJSON(ctx.stdout, result)
		}
		var text strings.Builder
		fmt.Fprintf(&text, "Deleted fleet %d. Deregistered %d members.\n", result.FleetID, result.DeregisteredCount)
		for _, member := range result.Members {
			fmt.Fprintf(&text, "  member %d: %s\n", member.MemberID, member.PaneStatus)
		}
		return writeOutput(ctx.stdout, text.String())
	})
}

func runMemberDelete(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, memberDelete, memberID)
	if err != nil {
		return err
	}
	return withDeleteDatabase(ctx, func(conn *sqlite3.Conn, databaseURL string, deadline time.Time) error {
		var status, warning string
		err := host.WithDeferredTermination(func() error {
			var err error
			status, warning, err = deleteMember(conn, databaseURL, parsed.positionID, deadline)
			return err
		})
		if warning != "" {
			fmt.Fprintln(ctx.stderr, warning)
		}
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			return writeBrokerJSON(ctx.stdout, lifecycle.DeletedMember{MemberID: parsed.positionID, PaneStatus: status})
		}
		return writeOutput(ctx.stdout, fmt.Sprintf("Member deleted.\n  member_id: %d\n  pane_id:   %s\n", parsed.positionID, status))
	})
}

func withDeleteDatabase(ctx commandContext, work func(*sqlite3.Conn, string, time.Time) error) (err error) {
	databaseURL, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	path, err := config.DatabasePath(databaseURL)
	if err != nil {
		return err
	}
	deadline := time.Now().Add(brokerDBBudget)
	conn, err := storage.Invocation(path, deadline)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	err = work(conn, databaseURL, deadline)
	if errors.Is(err, context.DeadlineExceeded) {
		return errors.New("operation exceeded its deadline")
	}
	return err
}

func deleteMember(conn *sqlite3.Conn, databaseURL string, memberID int64, deadline time.Time) (string, string, error) {
	for {
		var member broker.MemberRecord
		err := storage.WithBudget(conn, deadline, func() error {
			var err error
			member, err = broker.ActiveMember(conn, memberID)
			return err
		})
		if err != nil {
			return "", "", err
		}
		status, warning, matched, err := deleteMemberSnapshot(conn, databaseURL, member, deadline)
		if matched || err != nil {
			return status, warning, err
		}
		remaining := time.Until(deadline)
		if remaining <= 0 {
			return "", "", context.DeadlineExceeded
		}
		time.Sleep(min(remaining, 50*time.Millisecond))
	}
}

func deleteMemberSnapshot(conn *sqlite3.Conn, databaseURL string, snapshot broker.MemberRecord, deadline time.Time) (
	status, warning string, matched bool, err error,
) {
	var held *panelock.PaneLock
	if snapshot.Placement.MuxPaneID != nil {
		if !time.Now().Before(deadline) {
			return "", "", false, context.DeadlineExceeded
		}
		held, err = panelock.AcquirePane(databaseURL, lifecycle.InputLockTarget(snapshot.Placement), deadline)
		if err != nil {
			return "", "", false, fmt.Errorf("member %d pane input: %w", snapshot.MemberID, err)
		}
		if held == nil {
			return "", "", false, fmt.Errorf("member %d's pane input remained busy for 5 seconds; member was not deleted.", snapshot.MemberID)
		}
		defer func() { err = errors.Join(err, held.Close()) }()
	}
	matched, err = revalidateMemberDeletion(conn, snapshot, deadline)
	if err != nil || !matched {
		return "", "", matched, err
	}
	if held == nil {
		return lifecycle.PendingPaneStatus, "", true, nil
	}
	director, err := broker.DirectorPlacement(conn, snapshot.FleetID)
	if err != nil {
		return "", "", true, err
	}
	runner := mux.SystemRunner{}
	if !runner.BinaryExists(director.Backend) {
		return "", "", true, fmt.Errorf("%s binary not found on PATH", director.Backend)
	}
	deleter := lifecycle.NewMultiplexerDeletionHost(mux.CallerServer{Backend: director.Backend, Name: director.MuxServer}, runner)
	layout, adjusted, err := lifecycle.AcquireDeletionLayout(databaseURL, snapshot.FleetID, deadline, panelock.LayoutLockWait, "member")
	if err != nil {
		return "", "", true, err
	}
	defer func() { err = errors.Join(err, layout.Close()) }()
	status, warning, err = lifecycle.EndMember(conn, databaseURL, &snapshot, held, layout, deleter, adjusted, func(*sqlite3.Conn) error {
		return nil
	})
	return status, warning, true, err
}

func revalidateMemberDeletion(conn *sqlite3.Conn, snapshot broker.MemberRecord, deadline time.Time) (matched bool, err error) {
	err = storage.WithBudget(conn, deadline, func() (err error) {
		tx, err := conn.BeginImmediate()
		if err != nil {
			return err
		}
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		current, err := broker.ActiveMember(conn, snapshot.MemberID)
		if err != nil {
			return err
		}
		if !lifecycle.MemberDeletionMatches(snapshot, current) {
			return nil
		}
		if current.Kind == "director" {
			return errors.New("cannot deregister the root Director; use 'cafleet fleet delete' instead")
		}
		if current.Placement.MuxPaneID == nil {
			identity, err := storage.ReadIdentity(conn)
			if err != nil {
				return err
			}
			changed, err := broker.DeregisterMemberRows(conn, current.MemberID)
			if err != nil {
				return err
			}
			if !changed {
				return errors.New("the revalidated member remains active until deregistration")
			}
			if err := identity.CheckFile(conn); err != nil {
				return err
			}
		}
		if err := tx.Commit(); err != nil {
			return err
		}
		matched = true
		return nil
	})
	return matched, err
}
