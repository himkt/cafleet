package delivery

import (
	"errors"
	"math"
	"strings"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func deliveryRecipient(conn *sqlite3.Conn, owner PreviewOwner, requireRunning bool) (int64, error) {
	if requireRunning && owner.Kind != "runner" {
		return 0, errors.New("delivery requires a runner owner")
	}
	expected, err := storage.DecodeIdentity(owner.DatabaseIdentityJSON)
	if err != nil {
		return 0, err
	}
	var recipient int64
	err = deliveryStatement(conn, `SELECT run.member_id, run.database_identity_json, identity.instance_id
		FROM member_runs AS run
		JOIN fleets AS fleet ON fleet.fleet_id=run.fleet_id AND fleet.director_member_id=run.director_member_id
		JOIN members AS recipient ON recipient.member_id=run.member_id AND recipient.fleet_id=run.fleet_id
		JOIN members AS director ON director.member_id=run.director_member_id AND director.fleet_id=run.fleet_id
		JOIN runtime_database_identity AS identity ON identity.singleton_id=1
		WHERE run.run_id=?1 AND run.owner_epoch=?2 AND run.owner_kind=?3 AND run.owner_pid=?4
		AND run.owner_start_identity=?5 AND run.member_id!=run.director_member_id
		AND (?6=0 OR (run.status='running' AND recipient.status='active' AND director.status='active'
			AND fleet.deleted_at IS NULL))`, func(stmt *sqlite3.Stmt) error {
		if !stmt.Step() {
			if err := stmt.Err(); err != nil {
				return err
			}
			return errors.New("stale delivery owner or run recipient")
		}
		stored, err := storage.DecodeIdentity(stmt.ColumnText(1))
		if err != nil {
			return err
		}
		if !stored.Same(expected) || stmt.ColumnText(2) != expected.InstanceID {
			return errors.New("delivery database identity changed")
		}
		recipient = stmt.ColumnInt64(0)
		return nil
	}, owner.RunID, owner.Epoch, owner.Kind, owner.PID, owner.StartIdentity, requireRunning)
	if err != nil {
		return 0, err
	}
	return recipient, expected.CheckFile(conn)
}

func RecoverPreview(conn *sqlite3.Conn, previous, reconciler PreviewOwner) (int64, error) {
	if previous.Epoch == math.MaxInt64 || reconciler.Epoch != previous.Epoch+1 ||
		reconciler.RunID != previous.RunID || reconciler.Kind != "reconciler" ||
		reconciler.PID <= 0 || strings.TrimSpace(reconciler.StartIdentity) == "" {
		return 0, errors.New("invalid preview recovery owner transition")
	}
	oldDB, err := storage.DecodeIdentity(previous.DatabaseIdentityJSON)
	if err != nil {
		return 0, err
	}
	newDB, err := storage.DecodeIdentity(reconciler.DatabaseIdentityJSON)
	if err != nil {
		return 0, err
	}
	if !oldDB.Same(newDB) {
		return 0, errors.New("preview recovery requires the original database identity")
	}
	var retired int64
	_, err = deliveryTransaction(conn, func() error {
		recipient, err := deliveryRecipient(conn, previous, false)
		if err != nil {
			return err
		}
		err = deliveryUpdate(conn, `UPDATE member_runs SET owner_epoch=?1, owner_kind='reconciler',
			owner_pid=?2, owner_start_identity=?3, recovery_origin_status=coalesce(recovery_origin_status, status),
			status='recovering' WHERE run_id=?4 AND owner_epoch=?5`,
			reconciler.Epoch, reconciler.PID, reconciler.StartIdentity, previous.RunID, previous.Epoch)
		if err != nil {
			return err
		}
		if conn.Changes() != 1 {
			return errors.New("preview recovery takeover lost ownership")
		}
		return deliveryStatement(conn, `UPDATE messages SET status_state='uncertain',
			status_timestamp=preview_reserved_at, preview_reserved_at=NULL
			WHERE to_member_id=?1 AND status_state='queued' AND preview_reserved_at IS NOT NULL
			RETURNING message_id`, func(stmt *sqlite3.Stmt) error {
			if stmt.Step() {
				retired = stmt.ColumnInt64(0)
				if stmt.Step() {
					return errors.New("preview recovery found multiple reserved messages")
				}
			}
			return stmt.Err()
		}, recipient)
	})
	if err != nil {
		return 0, err
	}
	return retired, nil
}
