package broker

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestInsertRunUsesCallerTransactionAndPreservesPolicy(t *testing.T) {
	for _, test := range []string{"omitted", "explicit default"} {
		t.Run(test, func(t *testing.T) {
			conn, path, spec := runWriteFixture(t)
			if test == "explicit default" {
				mode, version := spec.ResolvedMode, "0.177.3"
				spec.RequestedMode, spec.NativeVersion = &mode, &version
			}
			reader := eventOpen(t, path)
			tx := conn.Begin()
			t.Cleanup(func() {
				if !conn.GetAutocommit() {
					if err := tx.Rollback(); err != nil {
						t.Error(err)
					}
				}
			})
			run, err := InsertRun(conn, spec)
			if err != nil {
				t.Fatal(err)
			}
			if run.RunID <= 0 || run.MemberID != spec.MemberID || run.FleetID != spec.FleetID || run.DirectorMemberID != spec.DirectorMemberID ||
				run.Backend != spec.Backend || run.LaunchNonce != spec.LaunchNonce || run.RuntimePath != spec.RuntimePath ||
				run.ResolvedMode != spec.ResolvedMode || !reflect.DeepEqual(run.RequestedMode, spec.RequestedMode) || !reflect.DeepEqual(run.NativeVersion, spec.NativeVersion) ||
				run.Status != "starting" || run.OwnerEpoch != 1 || run.OwnerKind != "creator" || run.CleanupState != "incomplete" ||
				run.OwnerPID != spec.OwnerPID || run.OwnerStartIdentity != spec.OwnerStartIdentity || run.StartedAt != nil || run.RunnerPID != nil {
				t.Fatalf("inserted run = %+v; want creation state and values from %+v", run, spec)
			}
			if !json.Valid([]byte(run.DatabaseIdentityJSON)) || run.DatabaseIdentity.CanonicalPath() != path {
				t.Fatalf("incorrect stored database identity: %v", run.DatabaseIdentityJSON)
			}
			if got, err := ValidateOwner(conn, run.Owner()); err != nil || !reflect.DeepEqual(got, run) {
				t.Fatalf("validate newly created owner inside caller transaction: %+v, %v", got, err)
			}
			if conn.GetAutocommit() || countRunWriteRows(t, reader, spec.MemberID) != 0 {
				t.Fatal("InsertRun published the row before the caller committed")
			}
			if err := tx.Commit(); err != nil {
				t.Fatal(err)
			}
			if stored, err := GetRun(reader, run.RunID); err != nil || !reflect.DeepEqual(stored, run) {
				t.Fatalf("read committed run = %+v, %v; want %+v", stored, err, run)
			}
		})
	}
}

func TestInsertRunRejectsInvalidAuthorityBeforeAllocating(t *testing.T) {
	const ownership = "invalid stored value for member_runs.ownership: member/fleet/Director mismatch"
	for _, test := range []struct {
		name   string
		change func(*testing.T, *sqlite3.Conn, *NewRun)
		want   string
	}{
		{"member from another fleet", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.MemberID = 15 }, ownership},
		{"fleet differs from placement", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.FleetID = 2 }, ownership},
		{"Director replaced by peer", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.DirectorMemberID = 13 }, ownership},
		{"Director selected as worker", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.MemberID = spec.DirectorMemberID }, ownership},
		{"inactive worker", func(t *testing.T, conn *sqlite3.Conn, _ *NewRun) {
			eventExec(t, conn, `UPDATE members SET status='deregistered' WHERE member_id=14;`)
		}, ownership},
		{"deleted fleet", func(t *testing.T, conn *sqlite3.Conn, _ *NewRun) {
			eventExec(t, conn, `UPDATE fleets SET deleted_at=created_at WHERE fleet_id=1;`)
		}, "fleet 1 is deleted"},
		{"identity for another database", func(t *testing.T, _ *sqlite3.Conn, spec *NewRun) {
			other, _ := eventFixture(t)
			run, err := GetRun(other, 31)
			if err != nil {
				t.Fatal(err)
			}
			spec.DatabaseIdentityJSON = run.DatabaseIdentityJSON
		}, "invalid stored value for database_identity_json: database identity mismatch"},
		{"relative runtime path", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.RuntimePath = "relative/runtime" },
			"invalid stored value for runtime_path: absolute path required"},
		{"invalid launch nonce", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.LaunchNonce = strings.Repeat("g", 64) },
			"invalid stored value for launch_nonce: invalid hexadecimal identity"},
		{"blank owner process generation", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.OwnerStartIdentity = " \t" },
			"invalid stored value for owner_start_identity: required nonempty value"},
		{"blank resolved mode", func(_ *testing.T, _ *sqlite3.Conn, spec *NewRun) { spec.ResolvedMode = "\n" },
			"invalid stored value for resolved_mode: required nonempty value"},
	} {
		t.Run(test.name, func(t *testing.T) {
			conn, path, spec := runWriteFixture(t)
			test.change(t, conn, &spec)
			before := readEventViewDB(t, path)
			_, err := InsertRun(conn, spec)
			messageTestError(t, err, test.want)
			assertEventViewDBUnchanged(t, path, before)
		})
	}
}

func TestValidateOwnerAcceptsEquivalentIdentityEncoding(t *testing.T) {
	conn, path, _ := runWriteFixture(t)
	before := readEventViewDB(t, path)
	want, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	owner := want.Owner()
	var fields map[string]json.RawMessage
	if err := json.Unmarshal([]byte(owner.DatabaseIdentityJSON), &fields); err != nil {
		t.Fatal(err)
	}
	owner.DatabaseIdentityJSON = fmt.Sprintf(`{ "instance_id": %s, "inode": %s, "device": %s, "canonical_path": %s }`,
		fields["instance_id"], fields["inode"], fields["device"], fields["canonical_path"])
	if got, err := ValidateOwner(conn, owner); err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("validate equivalent owner = %+v, %v; want %+v", got, err, want)
	}
	owner.OwnerKind = "creator"
	_, err = ValidateOwner(conn, owner)
	messageTestError(t, err, "invalid stored value for member_runs.owner: stale ownership token")
	assertEventViewDBUnchanged(t, path, before)
}

func TestOwnedTransactionFencesPreviousOwnerBeforeWork(t *testing.T) {
	conn, path, _ := runWriteFixture(t)
	run, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	peer := eventOpen(t, path)
	eventExec(t, peer, `UPDATE member_runs SET owner_epoch=3,owner_kind='reconciler',owner_pid=100,owner_start_identity='takeover',status='recovering' WHERE run_id=31;`)
	before := readEventViewDB(t, path)
	err = ownedTransaction(conn, run.Owner(), func(RunRecord) error {
		t.Fatal("work ran using the previous owner's token")
		return nil
	})
	messageTestError(t, err, "invalid stored value for member_runs.owner: stale ownership token")
	assertEventViewDBUnchanged(t, path, before)
	if !conn.GetAutocommit() {
		t.Fatal("a fenced owner left a transaction open")
	}

	current, err := GetRun(peer, 31)
	if err != nil {
		t.Fatal(err)
	}
	if err := ownedTransaction(conn, current.Owner(), func(bound RunRecord) error {
		if conn.GetAutocommit() || !reflect.DeepEqual(bound, current) {
			t.Fatalf("new owner's work received %+v outside its expected transaction", bound)
		}
		return conn.Exec(`UPDATE member_runs SET last_health_at='2026-10-26T10:02:00Z' WHERE run_id=31;`)
	}); err != nil {
		t.Fatal(err)
	}
	assertRunWriteHealth(t, peer, "2026-10-26T10:02:00Z")
}

func TestOwnedTransactionRollsBackCallbackAndCommitFailures(t *testing.T) {
	for _, boundary := range []string{"callback", "commit"} {
		t.Run(boundary, func(t *testing.T) {
			conn, path, _ := runWriteFixture(t)
			run, err := GetRun(conn, 31)
			if err != nil {
				t.Fatal(err)
			}
			peer := eventOpen(t, path)
			before := readEventViewDB(t, path)
			callbackErr := errors.New("fixture callback failure")
			if boundary == "commit" {
				conn.CommitHook(func() bool { return false })
				defer conn.CommitHook(nil)
			}
			const health = "2026-10-26T10:02:00Z"
			err = ownedTransaction(conn, run.Owner(), func(bound RunRecord) error {
				if conn.GetAutocommit() || !reflect.DeepEqual(bound, run) {
					t.Fatalf("work received %+v outside its expected transaction", bound)
				}
				if err := conn.Exec(`UPDATE member_runs SET last_health_at=` + sqlite3.Quote(health) + ` WHERE run_id=31;`); err != nil {
					return err
				}
				assertRunWriteHealth(t, conn, health)
				assertRunWriteHealth(t, peer, "")
				if boundary == "callback" {
					return callbackErr
				}
				return nil
			})
			if err == nil || boundary == "callback" && !errors.Is(err, callbackErr) {
				t.Fatalf("owned transaction failure was lost: %v", err)
			}
			if !conn.GetAutocommit() {
				t.Fatal("failed writer left its transaction open")
			}
			assertEventViewDBUnchanged(t, path, before)
			assertRunWriteHealth(t, peer, "")
			conn.CommitHook(nil)
			if err := ownedTransaction(conn, run.Owner(), func(RunRecord) error {
				return conn.Exec(`UPDATE member_runs SET last_health_at=` + sqlite3.Quote(health) + ` WHERE run_id=31;`)
			}); err != nil {
				t.Fatalf("retry after %s failure: %v", boundary, err)
			}
			assertRunWriteHealth(t, peer, health)
		})
	}
}

func runWriteFixture(t *testing.T) (*sqlite3.Conn, string, NewRun) {
	t.Helper()
	conn, path := eventFixture(t)
	eventExec(t, conn, `
		INSERT INTO fleets(fleet_id,name,created_at) VALUES (2,'Foreign fleet','fixture');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
			(14,1,'New worker','active','fixture'),(15,2,'Foreign worker','active','fixture'),(16,2,'Foreign Director','active','fixture');
		UPDATE fleets SET director_member_id=16 WHERE fleet_id=2;`)
	existing, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	return conn, path, NewRun{
		MemberID: 14, FleetID: 1, DirectorMemberID: 11, Backend: "codex",
		DatabaseIdentityJSON: existing.DatabaseIdentityJSON, LaunchNonce: strings.Repeat("a", 64),
		RuntimePath: filepath.Join(filepath.Dir(path), "new-runtime"), ResolvedMode: "approve-for-me",
		OwnerPID: int64(os.Getpid()), OwnerStartIdentity: "fixture-creator-start",
	}
}

func countRunWriteRows(t *testing.T, conn *sqlite3.Conn, memberID int64) int64 {
	t.Helper()
	return messageTestCount(t, conn, fmt.Sprintf(`SELECT count(*) FROM member_runs WHERE member_id=%d`, memberID))
}

func assertRunWriteHealth(t *testing.T, conn *sqlite3.Conn, want string) {
	t.Helper()
	run, err := GetRun(conn, 31)
	if err != nil {
		t.Fatal(err)
	}
	if want == "" {
		if run.LastHealthAt != nil {
			t.Fatalf("unexpected last health timestamp %q", *run.LastHealthAt)
		}
		return
	}
	assertRunValue(t, "last health timestamp", run.LastHealthAt, want)
}
