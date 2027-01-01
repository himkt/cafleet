package lifecycle

import (
	"errors"
	"fmt"
	"math"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type PendingMemberSpec struct {
	FleetID                   int64
	Name, Description         string
	Placement                 broker.Placement
	WindowName                string
	AdvancesWindowOrdinalFrom *int64
}

type RunSettings struct {
	DatabaseIdentity             storage.Identity
	Creator                      host.ProcessIdentity
	LaunchNonce, ResolvedMode    string
	RequestedMode, NativeVersion *string
}

type PendingRegistration struct {
	Member broker.RegisteredMember
	Run    broker.RunRecord
	Paths  artifact.Paths
}

func RegisterPendingRun(conn *sqlite3.Conn, member PendingMemberSpec, settings RunSettings, deadline time.Time) (*PendingRegistration, error) {
	if !conn.GetAutocommit() {
		return nil, errors.New("pending run registration requires an idle SQLite connection")
	}
	var committed *PendingRegistration
	err := storage.WithBudget(conn, deadline, func() error {
		current, err := storage.ReadIdentity(conn)
		if err != nil {
			return err
		}
		if !current.Same(settings.DatabaseIdentity) {
			return errors.New("runtime database identity changed")
		}
		if member.Placement.MuxWindowID != nil || member.Placement.MuxWindowName != nil || member.Placement.MuxPaneID != nil {
			return errors.New("pending run registration requires a pending member placement")
		}
		committed, err = registerPendingTransaction(conn, member, settings)
		if err != nil {
			return err
		}
		return conn.GetInterrupt().Err()
	})
	return committed, err
}

func registerPendingTransaction(conn *sqlite3.Conn, member PendingMemberSpec, settings RunSettings) (_ *PendingRegistration, err error) {
	tx, err := conn.BeginImmediate()
	if err != nil {
		return nil, err
	}
	defer func() {
		if interrupt := conn.GetInterrupt().Err(); interrupt != nil && errors.Is(err, sqlite3.INTERRUPT) {
			err = interrupt
		}
		if !conn.GetAutocommit() {
			if cleanup := tx.Rollback(); cleanup != nil {
				err = errors.Join(err, fmt.Errorf("rolling back pending run registration failed: %w", cleanup))
			}
		}
	}()
	registered, directorID, err := broker.RegisterMemberRows(conn, member.FleetID, member.Name, member.Description, member.Placement)
	if err != nil {
		return nil, err
	}
	if err := advancePendingWindow(conn, member); err != nil {
		return nil, err
	}
	next, err := reservePendingRunID(conn)
	if err != nil {
		return nil, err
	}
	paths, err := artifact.ForRun(settings.DatabaseIdentity, next)
	if err != nil {
		return nil, err
	}
	identityJSON, err := settings.DatabaseIdentity.CanonicalJSON()
	if err != nil {
		return nil, err
	}
	run, err := broker.InsertRun(conn, broker.NewRun{
		MemberID: registered.MemberID, FleetID: member.FleetID, DirectorMemberID: directorID,
		Backend: member.Placement.CodingAgent, DatabaseIdentityJSON: string(identityJSON),
		LaunchNonce: settings.LaunchNonce, RuntimePath: paths.RunDir,
		RequestedMode: settings.RequestedMode, ResolvedMode: settings.ResolvedMode, NativeVersion: settings.NativeVersion,
		OwnerPID: int64(settings.Creator.PID), OwnerStartIdentity: settings.Creator.StartIdentity,
	})
	if err != nil {
		return nil, err
	}
	if run.RunID != next {
		return nil, errors.New("atomic run allocation changed its reserved ID")
	}
	if err := conn.GetInterrupt().Err(); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return &PendingRegistration{Member: registered, Run: run, Paths: paths}, nil
}

func advancePendingWindow(conn *sqlite3.Conn, member PendingMemberSpec) (err error) {
	if member.AdvancesWindowOrdinalFrom == nil {
		return nil
	}
	stmt, _, err := conn.Prepare(`UPDATE fleets SET last_window_ordinal=?1 WHERE fleet_id=?2 AND last_window_ordinal=?3`)
	if err != nil {
		return err
	}
	defer func() {
		if closeErr := stmt.Close(); err == nil {
			err = closeErr
		}
	}()
	if err := errors.Join(stmt.BindInt64(1, member.Placement.WindowOrdinal), stmt.BindInt64(2, member.FleetID),
		stmt.BindInt64(3, *member.AdvancesWindowOrdinalFrom)); err != nil {
		return err
	}
	if err := stmt.Exec(); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return fmt.Errorf("fleet %d window ordinal changed under the layout lock", member.FleetID)
	}
	return nil
}

func reservePendingRunID(conn *sqlite3.Conn) (_ int64, err error) {
	stmt, _, err := conn.Prepare(`SELECT seq FROM main.sqlite_sequence WHERE name='member_runs'`)
	if err != nil {
		return 0, err
	}
	defer func() {
		if closeErr := stmt.Close(); err == nil {
			err = closeErr
		}
	}()
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return 0, err
		}
		return 1, nil
	}
	if stmt.ColumnType(0) != sqlite3.INTEGER {
		return 0, errors.New("member run sequence requires a SQLite integer")
	}
	sequence := stmt.ColumnInt64(0)
	if sequence < 0 || sequence == math.MaxInt64 {
		return 0, fmt.Errorf("invalid member run sequence %d", sequence)
	}
	if stmt.Step() {
		return 0, errors.New("member run sequence has multiple rows")
	}
	if err := stmt.Err(); err != nil {
		return 0, err
	}
	return sequence + 1, nil
}
