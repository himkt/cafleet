package broker

import (
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type RunOwner struct {
	RunID, OwnerEpoch, OwnerPID              int64
	OwnerKind                                OwnerKind
	OwnerStartIdentity, DatabaseIdentityJSON string
}

func (run RunRecord) Owner() RunOwner {
	return RunOwner{
		RunID: run.RunID, OwnerEpoch: run.OwnerEpoch, OwnerPID: run.OwnerPID,
		OwnerKind: run.OwnerKind, OwnerStartIdentity: run.OwnerStartIdentity,
		DatabaseIdentityJSON: run.DatabaseIdentityJSON,
	}
}

func validateOwner(conn *sqlite3.Conn, owner RunOwner) (RunRecord, error) {
	run, err := GetRun(conn, owner.RunID)
	if err != nil {
		return RunRecord{}, err
	}
	if run.OwnerEpoch != owner.OwnerEpoch || run.OwnerKind != owner.OwnerKind ||
		run.OwnerPID != owner.OwnerPID || run.OwnerStartIdentity != owner.OwnerStartIdentity ||
		!sameEventJSON(jsontext.Value(run.DatabaseIdentityJSON), jsontext.Value(owner.DatabaseIdentityJSON)) {
		return RunRecord{}, eventInvalid("member_runs.owner", "stale ownership token")
	}
	if err := checkRunDatabase(conn, run); err != nil {
		return RunRecord{}, err
	}
	if err := checkHistoricalRunOwnership(conn, run); err != nil {
		return RunRecord{}, err
	}
	return run, nil
}

func checkRunDatabase(conn *sqlite3.Conn, run RunRecord) (err error) {
	const field = "member_runs.database_identity_json"
	mismatch := eventInvalid(field, "database identity changed")
	fields, err := eventObject(jsontext.Value(run.DatabaseIdentityJSON), field)
	if err != nil {
		return err
	}
	if len(fields) != 4 {
		return mismatch
	}
	stmt, _, err := conn.Prepare(`SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1`)
	if err != nil {
		return databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return databaseError(err)
		}
		return mismatch
	}
	instance, err := readText(stmt, 0)
	if err != nil {
		return err
	}
	if instance != run.DatabaseIdentity.InstanceID {
		return mismatch
	}
	if err := run.DatabaseIdentity.CheckFile(conn); err != nil {
		return mismatch
	}
	return nil
}

func checkHistoricalRunOwnership(conn *sqlite3.Conn, run RunRecord) error {
	memberFleet, _, err := messageMemberFleet(conn, run.MemberID)
	if err != nil {
		return err
	}
	directorFleet, _, err := messageMemberFleet(conn, run.DirectorMemberID)
	if err != nil {
		return err
	}
	fleet, err := RequireFleet(conn, run.FleetID)
	if err != nil {
		return err
	}
	if min(run.MemberID, run.FleetID, run.DirectorMemberID) <= 0 ||
		memberFleet != run.FleetID || directorFleet != run.FleetID ||
		fleet.DirectorMemberID != run.DirectorMemberID || run.MemberID == run.DirectorMemberID {
		return eventInvalid("member_runs.ownership", "member/fleet/Director mismatch")
	}
	return nil
}

func ownedTransaction(conn *sqlite3.Conn, owner RunOwner, work func(RunRecord) error) error {
	deadline := time.Now().Add(5 * time.Second)
	return storage.WithBudget(conn, deadline, func() (err error) {
		tx, err := conn.BeginImmediate()
		if err != nil {
			return databaseError(err)
		}
		defer func() {
			if !conn.GetAutocommit() {
				if cleanup := tx.Rollback(); cleanup != nil {
					err = errors.Join(err, fmt.Errorf("failed to roll back owner transaction: %w", databaseError(cleanup)))
				}
			}
		}()
		run, err := validateOwner(conn, owner)
		if err != nil {
			return err
		}
		if err := work(run); err != nil {
			return err
		}
		if err := run.DatabaseIdentity.CheckFile(conn); err != nil {
			return eventInvalid("member_runs.database_identity_json", "database identity changed")
		}
		if err := conn.GetInterrupt().Err(); err != nil {
			return err
		}
		return databaseError(tx.Commit())
	})
}
