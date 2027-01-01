package broker

import (
	"encoding/hex"
	"encoding/json/jsontext"
	"errors"
	"path/filepath"
	"strings"

	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type NewRun struct {
	MemberID, FleetID, DirectorMemberID                     int64
	Backend, DatabaseIdentityJSON, LaunchNonce, RuntimePath string
	RequestedMode, NativeVersion                            *string
	ResolvedMode                                            string
	OwnerPID                                                int64
	OwnerStartIdentity                                      string
}

func InsertRun(conn *sqlite3.Conn, newRun NewRun) (RunRecord, error) {
	identity, err := decodeExactRunIdentity(newRun.DatabaseIdentityJSON)
	if err != nil {
		return RunRecord{}, err
	}
	if strings.TrimSpace(newRun.OwnerStartIdentity) == "" {
		return RunRecord{}, eventInvalid("owner_start_identity", "required nonempty value")
	}
	if strings.TrimSpace(newRun.ResolvedMode) == "" {
		return RunRecord{}, eventInvalid("resolved_mode", "required nonempty value")
	}
	if _, err := hex.DecodeString(newRun.LaunchNonce); err != nil || len(newRun.LaunchNonce) != 64 {
		return RunRecord{}, eventInvalid("launch_nonce", "invalid hexadecimal identity")
	}
	if !filepath.IsAbs(newRun.RuntimePath) {
		return RunRecord{}, eventInvalid("runtime_path", "absolute path required")
	}
	current, err := storage.ReadIdentity(conn)
	if err != nil {
		return RunRecord{}, err
	}
	if !current.Same(identity) {
		return RunRecord{}, eventInvalid("database_identity_json", "database identity mismatch")
	}
	fleet, err := RequireLiveFleet(conn, newRun.FleetID)
	if err != nil {
		return RunRecord{}, err
	}
	if fleet.DirectorMemberID != newRun.DirectorMemberID || newRun.MemberID == newRun.DirectorMemberID {
		return RunRecord{}, eventInvalid("member_runs.ownership", "member/fleet/Director mismatch")
	}
	memberFleet, active, err := messageMemberFleet(conn, newRun.MemberID)
	if err != nil {
		return RunRecord{}, err
	}
	if !active || memberFleet != newRun.FleetID {
		return RunRecord{}, eventInvalid("member_runs.ownership", "member/fleet/Director mismatch")
	}
	canonical, err := identity.CanonicalJSON()
	if err != nil {
		return RunRecord{}, err
	}
	if err := execStatement(conn, `INSERT INTO member_runs(member_id,fleet_id,director_member_id,backend,database_identity_json,
			launch_nonce,runtime_path,requested_mode,resolved_mode,status,native_version,owner_epoch,
			owner_kind,owner_pid,owner_start_identity,cleanup_state)
		VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'starting',?10,1,'creator',?11,?12,'incomplete')`,
		func(stmt *sqlite3.Stmt) error {
			return errors.Join(
				stmt.BindInt64(1, newRun.MemberID), stmt.BindInt64(2, newRun.FleetID), stmt.BindInt64(3, newRun.DirectorMemberID),
				stmt.BindText(4, newRun.Backend), stmt.BindText(5, string(canonical)), stmt.BindText(6, newRun.LaunchNonce),
				stmt.BindText(7, newRun.RuntimePath), bindRegistrationText(stmt, 8, newRun.RequestedMode),
				stmt.BindText(9, newRun.ResolvedMode), bindRegistrationText(stmt, 10, newRun.NativeVersion),
				stmt.BindInt64(11, newRun.OwnerPID), stmt.BindText(12, newRun.OwnerStartIdentity),
			)
		}); err != nil {
		return RunRecord{}, err
	}
	return GetRun(conn, conn.LastInsertRowID())
}

func decodeExactRunIdentity(raw string) (storage.Identity, error) {
	const field = "database_identity_json"
	fields, err := eventObject(jsontext.Value(raw), field)
	if err != nil {
		return storage.Identity{}, err
	}
	identity, err := storage.DecodeIdentity(raw)
	if err != nil {
		return storage.Identity{}, invalidRunIdentity(raw, err)
	}
	if len(fields) != 4 {
		return storage.Identity{}, eventInvalid(field, "database identity mismatch")
	}
	return identity, nil
}
