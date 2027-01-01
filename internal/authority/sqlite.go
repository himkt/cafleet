package authority

import (
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func sameOwner(got, want Owner) bool {
	gotJSON, wantJSON := got.DatabaseIdentityJSON, want.DatabaseIdentityJSON
	got.DatabaseIdentityJSON, want.DatabaseIdentityJSON = "", ""
	if got != want || got.Kind != "runner" {
		return false
	}
	gotDB, gotErr := storage.DecodeIdentity(gotJSON)
	wantDB, wantErr := storage.DecodeIdentity(wantJSON)
	return gotErr == nil && wantErr == nil && gotDB.Same(wantDB)
}

func (c *Controller) validateDurable(live Observation, deadline time.Time) error {
	return c.withBudget(deadline, func() error {
		if err := c.checkAssociation(live); err != nil {
			return err
		}
		if err := c.conn.GetInterrupt().Err(); err != nil {
			return err
		}
		return c.checkDeadline(deadline)
	})
}

func (c *Controller) writeStage(live Observation, deadline time.Time, write func() (Reply, error)) (reply Reply, err error, busy bool) {
	err = c.withBudget(deadline, func() (err error) {
		tx, err := c.conn.BeginImmediate()
		if err != nil {
			if contextErr := c.conn.GetInterrupt().Err(); contextErr != nil {
				return errors.Join(contextErr, err)
			}
			if deadlineErr := c.checkDeadline(deadline); deadlineErr != nil {
				return deadlineErr
			}
			if errors.Is(err, sqlite3.BUSY) && c.conn.GetAutocommit() {
				busy = true
				return nil
			}
			return err
		}
		defer func() {
			if !c.conn.GetAutocommit() {
				if rollback := tx.Rollback(); rollback != nil {
					err = errors.Join(err, fmt.Errorf("release permission write transaction: %w", rollback))
				}
			}
		}()
		if err := c.checkAssociation(live); err != nil {
			return err
		}
		if err := c.conn.GetInterrupt().Err(); err != nil {
			return err
		}
		if err := c.checkDeadline(deadline); err != nil {
			return err
		}
		// Keep takeover excluded until the guarded write returns.
		reply, err = write()
		return err
	})
	return reply, err, busy
}

func (c *Controller) withBudget(deadline time.Time, work func() error) error {
	start := time.Now()
	remaining := deadline.Sub(c.clock())
	if remaining <= 0 {
		return errDeadline
	}
	if !c.conn.GetAutocommit() {
		return errors.New("permission authority requires an idle SQLite connection")
	}
	return storage.WithBudget(c.conn, start.Add(remaining), work)
}

func (c *Controller) checkAssociation(live Observation) (err error) {
	owner, episode := c.owner, live.Episode
	if owner.Kind != "runner" || owner.RunID <= 0 || episode.MemberID <= 0 || episode.FleetID <= 0 ||
		episode.DirectorID <= 0 || episode.InteractionID <= 0 || episode.EpisodeSeq <= 0 ||
		episode.EventID <= 0 || episode.MessageID <= 0 || episode.OpeningRule == "" {
		return errors.New("invalid permission owner or episode identity")
	}
	expected, err := storage.DecodeIdentity(owner.DatabaseIdentityJSON)
	if err != nil {
		return err
	}
	const query = `SELECT run.database_identity_json, db.instance_id, interaction.classification
		FROM member_runs AS run
		JOIN fleets AS fleet ON fleet.fleet_id=run.fleet_id AND fleet.director_member_id=run.director_member_id
		JOIN members AS member ON member.member_id=run.member_id AND member.fleet_id=run.fleet_id
		JOIN members AS director ON director.member_id=run.director_member_id AND director.fleet_id=run.fleet_id
		JOIN member_interactions AS interaction ON interaction.run_id=run.run_id
		JOIN member_runtime_events AS event ON event.run_id=run.run_id AND event.interaction_id=interaction.interaction_id
		JOIN messages AS message ON message.message_id=event.message_id
			AND message.from_member_id=run.member_id AND message.to_member_id=run.director_member_id
		JOIN runtime_database_identity AS db ON db.singleton_id=1
		WHERE run.run_id=?1 AND run.owner_epoch=?2 AND run.owner_pid=?3
			AND run.member_id=?4 AND run.fleet_id=?5 AND run.director_member_id=?6
			AND interaction.interaction_id=?7 AND interaction.episode_seq=?8 AND event.event_id=?9 AND message.message_id=?10
			AND run.owner_start_identity=?11 AND run.launch_nonce=?12 AND run.backend=?13
			AND run.status='running' AND run.owner_kind='runner' AND run.member_id!=run.director_member_id
			AND fleet.deleted_at IS NULL AND member.status='active' AND director.status='active'
			AND interaction.closed_at IS NULL AND interaction.classification IN ('permission_request','question')
			AND event.kind='interaction_opened' AND event.archive_reason IS NULL
			AND json_extract(event.payload_json,'$.evidence.rule_id')=?14`
	stmt, _, err := c.conn.Prepare(query)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	ids := []int64{owner.RunID, owner.Epoch, owner.PID, episode.MemberID, episode.FleetID, episode.DirectorID,
		episode.InteractionID, episode.EpisodeSeq, episode.EventID, episode.MessageID}
	for index, id := range ids {
		if err := stmt.BindInt64(index+1, id); err != nil {
			return err
		}
	}
	for index, value := range []string{owner.StartIdentity, owner.Nonce, owner.Backend, episode.OpeningRule} {
		if err := stmt.BindText(len(ids)+index+1, value); err != nil {
			return err
		}
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return err
		}
		return errors.New("permission owner or opening event association changed")
	}
	stored, err := storage.DecodeIdentity(stmt.ColumnText(0))
	if err != nil {
		return err
	}
	if !expected.Same(stored) || stmt.ColumnText(1) != expected.InstanceID {
		return errors.New("permission database identity changed")
	}
	if live.Request != nil && stmt.ColumnText(2) != live.Request.Kind {
		return errors.New("permission interaction classification changed")
	}
	return expected.CheckFile(c.conn)
}
