package lifecycle

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

type Prepared struct {
	Identity artifact.ControlIdentity
	Runner   host.ProcessIdentity
}

type Started struct {
	Identity      artifact.ControlIdentity
	Runner, Child host.ProcessIdentity
}

type LaunchOutcome struct {
	Member    broker.RegisteredMember
	Run       broker.RunRecord
	Placement broker.Placement
	Started   Started
}

type LaunchHost interface {
	Now() time.Time
	WallStamp() string
	CurrentExecutable() (string, error)
	SplitRunner(paneName string, argv []string, deadline time.Time) (mux.SpawnedPane, error)
	WaitPrepared(descriptor artifact.LaunchDescriptor, deadline time.Time) (Prepared, error)
	Start(prepared Prepared, placement broker.Placement, deadline time.Time) (Started, error)
	ShutdownOwned(run broker.RunRecord, deadlines ShutdownDeadlines) (ShutdownOutcome, error)
	ClosePane(pane mux.SpawnedPane, deadline time.Time) error
	RestoreLayoutAfterClose(pane mux.SpawnedPane, deadline time.Time) error
}

type registeredLaunch struct {
	conn               *sqlite3.Conn
	host               LaunchHost
	pending            *PendingRegistration
	artifacts          *artifact.RunArtifacts
	existingDescriptor *os.File
	writtenDescriptor  bool
	pane               *mux.SpawnedPane
	splitCleanup       *mux.PaneCleanup
}

func CreateRegistered(conn *sqlite3.Conn, member PendingMemberSpec, settings RunSettings,
	prepare func(*sqlite3.Conn, *PendingRegistration) (*artifact.RunArtifacts, artifact.SpawnSpec, error),
	host LaunchHost, deadline time.Time) (_ LaunchOutcome, err error) {
	pending, err := RegisterPendingRun(conn, member, settings, deadline)
	if pending == nil {
		return LaunchOutcome{}, err
	}
	launch := registeredLaunch{conn: conn, host: host, pending: pending}
	completed := false
	defer func() {
		if interrupted := recover(); interrupted != nil {
			defer panic(interrupted)
			_ = launch.compensate()
		} else if !completed {
			err = errors.Join(err, guardLaunchCleanup("launch compensation panicked; explicit reconciliation required", launch.compensate))
		}
	}()
	if err != nil {
		return LaunchOutcome{}, err
	}
	if err := checkLaunchDeadline(host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	preparation := *pending
	artifacts, spawn, err := prepare(conn, &preparation)
	if err != nil {
		return LaunchOutcome{}, err
	}
	outcome, err := launch.start(member.WindowName, artifacts, spawn, deadline)
	completed = err == nil
	return outcome, err
}

func (launch *registeredLaunch) start(windowName string, artifacts *artifact.RunArtifacts, spawn artifact.SpawnSpec, deadline time.Time) (LaunchOutcome, error) {
	if err := checkLaunchDeadline(launch.host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	var run broker.RunRecord
	var descriptor artifact.LaunchDescriptor
	err := storage.WithBudget(launch.conn, deadline, func() error {
		var err error
		run, err = broker.ValidateOwner(launch.conn, launch.pending.Run.Owner())
		if err != nil {
			return err
		}
		paths, err := artifact.ValidateRunPaths(launch.conn, run)
		if err != nil {
			return err
		}
		if artifacts == nil || artifacts.Paths != launch.pending.Paths || artifacts.Paths != paths {
			return errors.New("prepared artifacts belong to a different pending run")
		}
		launch.artifacts = artifacts
		descriptor, err = artifact.NewLaunchDescriptor(run, spawn)
		if err != nil {
			return err
		}
		return launch.publishDescriptor(descriptor)
	})
	if err != nil {
		return LaunchOutcome{}, err
	}
	executable, err := launch.host.CurrentExecutable()
	if err != nil {
		return LaunchOutcome{}, err
	}
	if !filepath.IsAbs(executable) {
		return LaunchOutcome{}, errors.New("absolute CAFleet executable required")
	}
	if !utf8.ValidString(executable) || strings.ContainsRune(executable, 0) {
		return LaunchOutcome{}, errors.New("CAFleet executable requires a valid UTF-8 path")
	}
	if err := checkLaunchDeadline(launch.host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	argv := []string{executable, "--database-url", "sqlite:///" + run.DatabaseIdentity.CanonicalPath(),
		"__member-run", "--descriptor", artifacts.Paths.Descriptor}
	pane, err := launch.host.SplitRunner(mux.MemberPaneName(run.MemberID, launch.pending.Member.Name), argv, deadline)
	if err != nil {
		var failure *mux.Error
		if errors.As(err, &failure) {
			launch.splitCleanup = failure.Cleanup
		}
		return LaunchOutcome{}, err
	}
	if pane.PaneID == "" {
		launch.splitCleanup = &mux.PaneCleanup{Kind: mux.CleanupUnknown}
		return LaunchOutcome{}, errors.New("runner split did not identify its pane")
	}
	launch.pane = &pane
	if err := checkLaunchDeadline(launch.host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	prepared, err := launch.host.WaitPrepared(descriptor, deadline)
	if err != nil {
		return LaunchOutcome{}, err
	}
	if err := checkLaunchDeadline(launch.host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	placement, err := launch.publishPrepared(run, prepared, windowName, deadline)
	if err != nil {
		return LaunchOutcome{}, err
	}
	if err := checkLaunchDeadline(launch.host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	started, err := launch.host.Start(prepared, placement, deadline)
	if err != nil {
		return LaunchOutcome{}, err
	}
	if err := checkLaunchDeadline(launch.host.Now(), deadline); err != nil {
		return LaunchOutcome{}, err
	}
	var current broker.RunRecord
	err = storage.WithBudget(launch.conn, deadline, func() error {
		var err error
		current, err = launch.verifyStarted(run, prepared, started)
		return err
	})
	if err != nil {
		return LaunchOutcome{}, err
	}
	if err := launch.removeDescriptor(); err != nil {
		return LaunchOutcome{}, err
	}
	if err := launch.closeDescriptorHandles(); err != nil {
		return LaunchOutcome{}, err
	}
	return LaunchOutcome{Member: launch.pending.Member, Run: current, Placement: placement, Started: started}, nil
}

func (launch *registeredLaunch) publishDescriptor(descriptor artifact.LaunchDescriptor) (err error) {
	path := launch.artifacts.Paths.Descriptor
	before, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		if err := launch.artifacts.WriteDescriptor(descriptor); err != nil {
			return err
		}
		launch.writtenDescriptor = true
		return nil
	}
	if err != nil {
		return err
	}
	file, err := os.OpenFile(path, unix.O_NOFOLLOW|unix.O_NONBLOCK, 0)
	if err != nil {
		return err
	}
	defer func() {
		if launch.existingDescriptor == nil {
			err = errors.Join(err, file.Close())
		}
	}()
	opened, err := file.Stat()
	if err != nil {
		return err
	}
	if !os.SameFile(before, opened) {
		return errors.New("descriptor identity changed during launch preparation")
	}
	existing, err := artifact.LoadDescriptor(launch.conn, path)
	if err != nil {
		return err
	}
	after, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !os.SameFile(opened, after) {
		return errors.New("descriptor identity changed during launch preparation")
	}
	if !existing.Identity.Same(descriptor.Identity) {
		return errors.New("pending launch descriptor differs from prepared inputs")
	}
	launch.existingDescriptor = file
	if existing.Spawn.Cwd != descriptor.Spawn.Cwd || existing.Spawn.Size != descriptor.Spawn.Size ||
		!slices.Equal(existing.Spawn.Argv, descriptor.Spawn.Argv) || !slices.Equal(existing.Spawn.Environment, descriptor.Spawn.Environment) {
		return errors.New("pending launch descriptor differs from prepared inputs")
	}
	return nil
}

func (launch *registeredLaunch) removeDescriptor() error {
	if launch.artifacts == nil {
		return nil
	}
	if launch.writtenDescriptor {
		return launch.artifacts.RemoveDescriptor()
	}
	if launch.existingDescriptor == nil {
		return nil
	}
	current, err := os.Lstat(launch.artifacts.Paths.Descriptor)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	opened, err := launch.existingDescriptor.Stat()
	if err != nil {
		return err
	}
	if !os.SameFile(opened, current) {
		return errors.New("descriptor identity changed before unlink")
	}
	return launch.artifacts.RemoveDescriptor()
}

func (launch *registeredLaunch) closeDescriptorHandles() error {
	err := launch.artifacts.Close()
	if launch.existingDescriptor != nil {
		err = errors.Join(err, launch.existingDescriptor.Close())
		launch.existingDescriptor = nil
	}
	return err
}

func (launch *registeredLaunch) publishPrepared(initial broker.RunRecord, prepared Prepared, windowName string, deadline time.Time) (broker.Placement, error) {
	if launch.pane.WindowID == "" || strings.TrimSpace(windowName) == "" {
		return broker.Placement{}, errors.New("pending placement requires a concrete window ID and name")
	}
	var placement broker.Placement
	err := storage.WithBudget(launch.conn, deadline, func() error {
		err := launchTransaction(launch.conn, func() error {
			run, err := broker.GetRun(launch.conn, initial.RunID)
			if err != nil {
				return err
			}
			if !prepared.Identity.Same(artifact.ControlIdentityFromRun(run)) || !sameRegisteredLaunch(initial, run) {
				return errors.New("control run/database/nonce/epoch identity mismatch")
			}
			if !nextLaunchRunner(initial, run) || !launchRunnerMatches(run, prepared.Runner) ||
				run.Status != "starting" || run.ChildPID != nil || run.ChildStartIdentity != nil {
				return errors.New("prepared owner or child state mismatch")
			}
			if _, err := artifact.ValidateRunPaths(launch.conn, run); err != nil {
				return err
			}
			member, err := broker.GetMember(launch.conn, run.MemberID, run.FleetID)
			if err != nil {
				return err
			}
			if member == nil {
				return errors.New("pending member became inactive")
			}
			err = execLaunchStatement(launch.conn, `UPDATE member_runs SET status='prepared',last_health_at=?1
				WHERE run_id=?2 AND owner_epoch=?3 AND status='starting'`, func(stmt *sqlite3.Stmt) error {
				return errors.Join(stmt.BindText(1, launch.host.WallStamp()), stmt.BindInt64(2, run.RunID), stmt.BindInt64(3, run.OwnerEpoch))
			})
			if err != nil {
				return err
			}
			if launch.conn.Changes() != 1 {
				return errors.New("prepared publication lost run ownership")
			}
			err = execLaunchStatement(launch.conn, `UPDATE member_placements SET mux_pane_id=?1, mux_window_id=?2, mux_window_name=?3
				WHERE member_id=?4 AND mux_pane_id IS NULL AND mux_window_id IS NULL AND mux_window_name IS NULL`, func(stmt *sqlite3.Stmt) error {
				return errors.Join(stmt.BindText(1, launch.pane.PaneID), stmt.BindText(2, launch.pane.WindowID),
					stmt.BindText(3, windowName), stmt.BindInt64(4, run.MemberID))
			})
			if err != nil {
				return err
			}
			if launch.conn.Changes() != 1 {
				return errors.New("pending placement vanished or changed before start")
			}
			return run.DatabaseIdentity.CheckFile(launch.conn)
		})
		if err != nil {
			return err
		}
		member, err := broker.GetMember(launch.conn, initial.MemberID, initial.FleetID)
		if err != nil {
			return err
		}
		if member == nil || !launchValueMatches(member.Placement.MuxPaneID, launch.pane.PaneID) ||
			!launchValueMatches(member.Placement.MuxWindowID, launch.pane.WindowID) || !launchValueMatches(member.Placement.MuxWindowName, windowName) {
			return errors.New("published placement vanished or changed before start")
		}
		placement = member.Placement
		return launch.conn.GetInterrupt().Err()
	})
	return placement, err
}

func (launch *registeredLaunch) verifyStarted(initial broker.RunRecord, prepared Prepared, started Started) (broker.RunRecord, error) {
	current, err := broker.GetRun(launch.conn, initial.RunID)
	if err != nil {
		return broker.RunRecord{}, err
	}
	if !started.Identity.Same(artifact.ControlIdentityFromRun(current)) || !started.Identity.Same(prepared.Identity) {
		return broker.RunRecord{}, errors.New("control run/database/nonce/epoch identity mismatch")
	}
	if !nextLaunchRunner(initial, current) || started.Runner != prepared.Runner || !launchRunnerMatches(current, started.Runner) ||
		started.Child.PID <= 0 || strings.TrimSpace(started.Child.StartIdentity) == "" ||
		!launchValueMatches(current.ChildPID, int64(started.Child.PID)) || !launchValueMatches(current.ChildStartIdentity, started.Child.StartIdentity) ||
		current.StartedAt == nil || !launchStatusStarted(current) {
		return broker.RunRecord{}, errors.New("started reply lacks a matching completed native spawn")
	}
	if _, err := artifact.ValidateRunPaths(launch.conn, current); err != nil {
		return broker.RunRecord{}, err
	}
	return current, launch.conn.GetInterrupt().Err()
}

func launchStatusStarted(run broker.RunRecord) bool {
	switch run.Status {
	case "running", "degraded":
		return true
	case "exited":
		return run.EndedAt != nil && run.ExitCode != nil
	default:
		return false
	}
}

func launchValueMatches[T comparable](recorded *T, value T) bool {
	return recorded != nil && *recorded == value
}

func launchRunnerMatches(run broker.RunRecord, runner host.ProcessIdentity) bool {
	return runner.PID > 0 && strings.TrimSpace(runner.StartIdentity) != "" &&
		run.OwnerPID == int64(runner.PID) && run.OwnerStartIdentity == runner.StartIdentity &&
		launchValueMatches(run.RunnerPID, int64(runner.PID)) && launchValueMatches(run.RunnerStartIdentity, runner.StartIdentity)
}

func sameRegisteredLaunch(initial, current broker.RunRecord) bool {
	expected := artifact.ControlIdentityFromRun(initial)
	expected.OwnerEpoch = current.OwnerEpoch
	return expected.Same(artifact.ControlIdentityFromRun(current))
}

func nextLaunchRunner(initial, current broker.RunRecord) bool {
	return initial.OwnerEpoch < math.MaxInt64 && current.OwnerEpoch == initial.OwnerEpoch+1 && current.OwnerKind == "runner"
}

func checkLaunchDeadline(now, deadline time.Time) error {
	if !now.Before(deadline) {
		return errors.New("operation exceeded its deadline")
	}
	return nil
}

func (launch *registeredLaunch) compensate() error {
	deadlines := NewShutdownDeadlines(launch.host.Now(), time.Second)
	deadline := deadlines.StorageDeadline()
	original := launch.conn.GetInterrupt()
	launch.conn.SetInterrupt(context.WithoutCancel(original))
	defer launch.conn.SetInterrupt(original)

	notes := []string{}
	var diagnostic error
	if err := guardLaunchCleanup("owned child cleanup panicked; explicit reconciliation required", func() error {
		current, err := launch.cleanupOwner(deadline)
		if err != nil || current.OwnerKind != "runner" {
			return err
		}
		outcome, err := launch.host.ShutdownOwned(current, deadlines)
		if err != nil {
			return err
		}
		notes = append(notes, outcome.Diagnostics...)
		for _, note := range outcome.Diagnostics {
			diagnostic = errors.Join(diagnostic, errors.New(note))
		}
		if outcome.CleanupState != "complete" && len(outcome.Diagnostics) == 0 {
			return errors.New("owned child cleanup remains unconfirmed")
		}
		return nil
	}); err != nil {
		notes = append(notes, err.Error())
		diagnostic = errors.Join(diagnostic, err)
	}
	if launch.pane != nil {
		closeErr := guardLaunchCleanup("owned pane cleanup panicked; explicit reconciliation required", func() error {
			return launch.host.ClosePane(*launch.pane, deadline)
		})
		if closeErr != nil {
			notes = append(notes, closeErr.Error())
			diagnostic = errors.Join(diagnostic, closeErr)
		} else if err := guardLaunchCleanup("layout restoration panicked", func() error {
			return launch.host.RestoreLayoutAfterClose(*launch.pane, deadline)
		}); err != nil {
			diagnostic = errors.Join(diagnostic, fmt.Errorf("pane %s was closed; layout restoration failed: %w", launch.pane.PaneID, err))
		}
	}
	if err := guardLaunchCleanup("owned descriptor cleanup panicked; explicit reconciliation required", func() error {
		if launch.artifacts == nil {
			return nil
		}
		var removalErr error
		if launch.existingDescriptor != nil {
			removalErr = launch.removeDescriptor()
		}
		return errors.Join(removalErr, launch.closeDescriptorHandles())
	}); err != nil {
		notes = append(notes, err.Error())
		diagnostic = errors.Join(diagnostic, err)
	}
	if cleanup := launch.splitCleanup; cleanup != nil {
		switch cleanup.Kind {
		case mux.CleanupUnknown:
			notes = append(notes, "pane ID unknown; pane cleanup unconfirmed")
		case mux.CleanupAttempted:
			if cleanup.Detail != "" {
				notes = append(notes, fmt.Sprintf("cleanup failed for pane %s", cleanup.PaneID))
			}
		}
	}
	if err := guardLaunchCleanup("pending run retirement panicked", func() error { return launch.retire(deadline, notes) }); err != nil {
		diagnostic = errors.Join(diagnostic, fmt.Errorf("rolling back pending run %d failed: %w", launch.pending.Run.RunID, err))
	}
	return diagnostic
}

func guardLaunchCleanup(panicMessage string, work func() error) (err error) {
	defer func() {
		if recover() != nil {
			err = errors.New(panicMessage)
		}
	}()
	return work()
}

func (launch *registeredLaunch) cleanupOwner(deadline time.Time) (broker.RunRecord, error) {
	var current broker.RunRecord
	err := storage.WithBudget(launch.conn, deadline, func() error {
		var err error
		current, err = launch.readCleanupOwner()
		return err
	})
	return current, err
}

func (launch *registeredLaunch) readCleanupOwner() (broker.RunRecord, error) {
	initial := launch.pending.Run
	current, err := broker.GetRun(launch.conn, initial.RunID)
	if err != nil {
		return broker.RunRecord{}, err
	}
	sameCreator := current.OwnerEpoch == initial.OwnerEpoch && current.OwnerKind == initial.OwnerKind &&
		current.OwnerPID == initial.OwnerPID && current.OwnerStartIdentity == initial.OwnerStartIdentity
	if !sameRegisteredLaunch(initial, current) || (!sameCreator && !nextLaunchRunner(initial, current)) {
		return broker.RunRecord{}, errors.New("pending launch cleanup lost run authority")
	}
	return broker.ValidateOwner(launch.conn, current.Owner())
}

func (launch *registeredLaunch) retire(deadline time.Time, notes []string) error {
	state := "complete"
	if len(notes) != 0 {
		state = "incomplete"
	}
	diagnostics, err := json.Marshal(notes)
	if err != nil {
		return err
	}
	return storage.WithBudget(launch.conn, deadline, func() error {
		return launchTransaction(launch.conn, func() error {
			run, err := launch.readCleanupOwner()
			if err != nil {
				return err
			}
			err = execLaunchStatement(launch.conn, `UPDATE member_runs SET status='failed',ended_at=coalesce(ended_at,?1),
				cleanup_state=?2,cleanup_diagnostics_json=?3 WHERE run_id=?4 AND launch_nonce=?5`, func(stmt *sqlite3.Stmt) error {
				return errors.Join(stmt.BindText(1, launch.host.WallStamp()), stmt.BindText(2, state), stmt.BindText(3, string(diagnostics)),
					stmt.BindInt64(4, run.RunID), stmt.BindText(5, run.LaunchNonce))
			})
			if err != nil {
				return err
			}
			if launch.conn.Changes() != 1 {
				return errors.New("pending launch retirement lost run ownership")
			}
			if _, err := broker.DeregisterMemberRows(launch.conn, run.MemberID); err != nil {
				return err
			}
			return run.DatabaseIdentity.CheckFile(launch.conn)
		})
	})
}

func launchTransaction(conn *sqlite3.Conn, work func() error) (err error) {
	tx, err := conn.BeginImmediate()
	if err != nil {
		return err
	}
	defer func() {
		if !conn.GetAutocommit() {
			if cleanup := tx.Rollback(); cleanup != nil {
				err = errors.Join(err, fmt.Errorf("rolling back launch transaction failed: %w", cleanup))
			}
		}
	}()
	if err := work(); err != nil {
		return err
	}
	if err := conn.GetInterrupt().Err(); err != nil {
		return err
	}
	return tx.Commit()
}

func execLaunchStatement(conn *sqlite3.Conn, query string, bind func(*sqlite3.Stmt) error) (err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return err
	}
	defer func() {
		if closeErr := stmt.Close(); err == nil {
			err = closeErr
		}
	}()
	if err := bind(stmt); err != nil {
		return err
	}
	return stmt.Exec()
}
