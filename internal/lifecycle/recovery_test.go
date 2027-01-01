//go:build darwin || linux

package lifecycle

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const recoveryTestStamp = "2026-01-01T00:00:01.000000+00:00"

func TestValidateRecoveryCompletionFencesStableIdentityAndOwnerAdvance(t *testing.T) {
	expected := broker.RunRecord{
		RunID: 21, MemberID: 12, FleetID: 1, DirectorMemberID: 11,
		Backend: "codex", LaunchNonce: strings.Repeat("a", 64), Status: "running", OwnerEpoch: 2,
		OwnerKind: "runner", OwnerPID: 1003, OwnerStartIdentity: "prior-runner",
	}
	for _, tc := range []struct {
		name   string
		valid  bool
		mutate func(*RecoveryCompletion)
	}{
		{"same owner with settled status", true, func(c *RecoveryCompletion) {
			c.Run.Status, c.Report.Status = "exited", "exited"
		}},
		{"single reconciler advance", true, func(c *RecoveryCompletion) {
			c.Run.OwnerEpoch, c.Run.OwnerKind, c.Run.OwnerPID, c.Run.OwnerStartIdentity = 3, "reconciler", 1004, "recovery"
		}},
		{"epoch gap", false, func(c *RecoveryCompletion) {
			c.Run.OwnerEpoch, c.Run.OwnerKind = 4, "reconciler"
		}},
		{"wrong owner kind", false, func(c *RecoveryCompletion) { c.Run.OwnerEpoch++ }},
		{"different launch nonce", false, func(c *RecoveryCompletion) { c.Run.LaunchNonce = strings.Repeat("b", 64) }},
		{"different child generation", false, func(c *RecoveryCompletion) {
			pid, start := int64(1005), "replacement-child"
			c.Run.ChildPID, c.Run.ChildStartIdentity = &pid, &start
		}},
		{"mismatched report member", false, func(c *RecoveryCompletion) { c.Report.MemberID++ }},
		{"mismatched report status", false, func(c *RecoveryCompletion) { c.Report.Status = "lost" }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			result := RecoveryCompletion{
				Run: expected, Report: RecoveryReport{RunID: expected.RunID, MemberID: expected.MemberID, Status: expected.Status},
			}
			tc.mutate(&result)
			if err := ValidateRecoveryCompletion(expected, result); (err == nil) != tc.valid {
				t.Fatalf("completion verdict=%v, want accepted=%t", err, tc.valid)
			}
		})
	}
}

func TestAdvanceRecoveryOwnerRetiresReservationOnlyOnCommit(t *testing.T) {
	f := newRecoveryTestFixture(t)
	before := f.durable(t)
	f.advance(t, f.run, false)
	if after := f.durable(t); after != before {
		t.Fatalf("rolled-back takeover changed durable state: before %s, after %s", before, after)
	}
	first := f.advance(t, f.run, true)
	if first.OwnerEpoch != 3 || first.OwnerKind != "reconciler" || first.Status != "recovering" ||
		first.OwnerPID != int64(f.process.PID) || first.OwnerStartIdentity != f.process.StartIdentity ||
		first.RecoveryOriginStatus == nil || *first.RecoveryOriginStatus != "running" {
		t.Fatalf("wrong committed owner: %+v", first)
	}
	const messages = `SELECT json_group_array(json_array(message_id,status_state,status_timestamp,preview_reserved_at))
		FROM (SELECT * FROM messages WHERE to_member_id=12 ORDER BY message_id)`
	want := `[[51,"uncertain","2026-01-01T00:00:00Z",null],[52,"queued","2026-01-01T00:00:00Z",null]]`
	if got := recoveryTestText(t, f.observer, messages); got != want {
		t.Fatalf("messages=%s, want %s", got, want)
	}
	const diagnostic = `["message 51: preview delivery uncertain after recovery takeover"]`
	if got := string(first.CleanupDiagnosticsJSON); got != diagnostic {
		t.Fatalf("takeover diagnostics=%s, want %s", got, diagnostic)
	}
	second := f.advance(t, first, true)
	if second.OwnerEpoch != 4 || second.RecoveryOriginStatus == nil || *second.RecoveryOriginStatus != "running" {
		t.Fatalf("retry lost original recovery status: %+v", second)
	}
	if got := recoveryTestText(t, f.observer, messages); got != want {
		t.Fatalf("retry modified the later queued message: %s", got)
	}
}

func TestRecoveryDefersWithoutChangingRowsOrDeletingDescriptor(t *testing.T) {
	for _, tc := range []struct {
		name     string
		evidence ProcessEvidence
		health   RecoveryHealth
	}{
		{"creator", ProcessTerminated, RecoveryHealth{Reason: "unreachable fixture"}},
		{"held lock", ProcessTerminated, RecoveryHealth{Reason: "unreachable fixture"}},
		{"owner alive", ProcessAlive, RecoveryHealth{Reason: "unreachable fixture"}},
		{"owner generation unknown", ProcessUnknown, RecoveryHealth{Reason: "unreachable fixture"}},
		{"matching health", ProcessTerminated, RecoveryHealth{Matching: true}},
		{"missing health diagnostic", ProcessTerminated, RecoveryHealth{}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newRecoveryTestFixture(t)
			if tc.name == "creator" {
				recoveryTestSQL(t, f.conn, "UPDATE member_runs SET owner_kind='creator',status='starting' WHERE run_id=21")
				f.run = recoveryTestRun(t, f.conn)
			}
			if tc.name == "held lock" {
				lock, err := artifact.AcquireRunLock(f.conn, f.run.Owner())
				if err != nil || lock == nil {
					t.Fatalf("hold run lock: %v", err)
				}
				defer recoveryTestClose(t, lock)
			}
			h := f.newHost(t)
			h.ownerEvidence, h.health = tc.evidence, tc.health
			before := f.durable(t)
			result, err := f.recover(h, f.run, f.placement)
			if tc.name == "missing health diagnostic" {
				recoveryTestError(t, err, "health uncertainty requires a diagnostic")
			} else if err != nil || result.Report.Outcome != LiveOrUnreachable || result.Run.Owner() != f.run.Owner() {
				t.Fatalf("deferral result=%+v error=%v", result, err)
			}
			if h.claimed || h.cleaned || h.unlinked || f.durable(t) != before {
				t.Fatal("deferral performed recovery effects")
			}
			f.assertDescriptor(t)
		})
	}
}

func TestRecoveryBorrowedPaneProofRequiresStartingIdentity(t *testing.T) {
	for _, tc := range []struct {
		name   string
		mutate func(*broker.RunRecord, *broker.Placement)
	}{
		{"nonce", func(run *broker.RunRecord, _ *broker.Placement) { run.LaunchNonce = strings.Repeat("b", 64) }},
		{"placement", func(_ *broker.RunRecord, placement *broker.Placement) { placement.MuxSession = "other" }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newRecoveryTestFixture(t)
			run, placement := f.run, f.placement
			tc.mutate(&run, &placement)
			h := f.newHost(t)
			before := f.durable(t)
			_, err := f.recover(h, run, placement)
			recoveryTestError(t, err, "borrowed recovery starting identity mismatch")
			if h.probed || h.claimed || f.durable(t) != before {
				t.Fatal("invalid starting identity reached the host or changed durable state")
			}
		})
	}
}

func TestRecoveryRechecksSnapshotUnderWriterBeforeClaimingOwnership(t *testing.T) {
	for _, missing := range []bool{false, true} {
		path := "retained"
		if missing {
			path = "missing"
		}
		for _, tc := range []struct{ name, update string }{
			{"foreign epoch", "UPDATE member_runs SET owner_epoch=3 WHERE run_id=21"},
			{"changed placement", "UPDATE member_placements SET mux_session='changed' WHERE member_id=12"},
			{"same owner settled", "UPDATE member_runs SET status='exited',cleanup_state='complete',exit_code=7,ended_at='" + recoveryTestStamp + "' WHERE run_id=21"},
		} {
			t.Run(path+"/"+tc.name, func(t *testing.T) {
				f := newRecoveryTestFixture(t)
				if missing {
					if err := os.Remove(f.paths.OwnerLock); err != nil {
						t.Fatal(err)
					}
				}
				h := f.newHost(t)
				var afterChange string
				h.beforeClaim = func() {
					recoveryTestSQL(t, f.observer, tc.update)
					afterChange = f.durable(t)
				}
				result, err := f.recover(h, f.run, f.placement)
				if tc.name == "same owner settled" {
					if err != nil || result.Report.Outcome != Recovered || result.Report.Status != "exited" || result.Run.OwnerEpoch != f.run.OwnerEpoch {
						t.Fatalf("in-flight completion result=%+v error=%v", result, err)
					}
				} else {
					recoveryTestError(t, err, "runtime ownership or placement changed during recovery")
				}
				if afterChange == "" || f.durable(t) != afterChange || h.cleaned || h.unlinked {
					t.Fatal("snapshot change did not fence recovery effects")
				}
				f.assertDescriptor(t)
			})
		}
	}
}

func TestRecoveryCallsOwnedCleanupAfterCommittedTakeover(t *testing.T) {
	f := newRecoveryTestFixture(t)
	h := f.newHost(t)
	h.incomplete = true
	h.atCleanup = func(run broker.RunRecord) {
		durable := recoveryTestRun(t, f.observer)
		if durable.Owner() != run.Owner() || durable.OwnerEpoch != f.run.OwnerEpoch+1 || durable.OwnerKind != "reconciler" ||
			durable.Status != "recovering" || durable.RecoveryOriginStatus == nil || *durable.RecoveryOriginStatus != "running" {
			t.Fatalf("cleanup ran before durable takeover: %+v", durable)
		}
		f.assertDescriptor(t)
		if got := recoveryTestText(t, f.observer, "SELECT status_state FROM messages WHERE message_id=51"); got != "uncertain" {
			t.Fatalf("cleanup saw unreconciled preview head %q", got)
		}
	}
	result, err := f.recover(h, f.run, f.placement)
	if err != nil || result.Report.Outcome != Recovering || result.Report.Status != "recovering" || !h.cleaned || h.unlinked {
		t.Fatalf("incomplete cleanup result=%+v error=%v", result, err)
	}
	if err := ValidateRecoveryCompletion(f.run, result); err != nil {
		t.Fatal(err)
	}
	f.assertDescriptor(t)
}

type recoveryTestFixture struct {
	conn, observer *sqlite3.Conn
	url            string
	run            broker.RunRecord
	placement      broker.Placement
	paneLock       *panelock.PaneLock
	paths          artifact.Paths
	process        host.ProcessIdentity
	descriptor     string
}

func newRecoveryTestFixture(t *testing.T) recoveryTestFixture {
	t.Helper()
	// Keep derived Unix socket names within the native address length.
	dir, err := os.MkdirTemp("/tmp", "cafleet-rec-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	root, err := filepath.EvalSymlinks(dir)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(root, "recovery.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := recoveryTestOpen(t, path)
	observer := recoveryTestOpen(t, path)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	identityJSON, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	paths, err := artifact.ForRun(identity, 21)
	if err != nil {
		t.Fatal(err)
	}
	process, err := host.InspectProcess(os.Getpid())
	if err != nil || process == nil {
		t.Fatalf("test owner generation: %v", err)
	}
	const created = "'2026-01-01T00:00:00Z'"
	recoveryTestSQL(t, conn, fmt.Sprintf(`
		INSERT INTO fleets (fleet_id,name,created_at) VALUES (1,'Recovery',%[1]s);
		INSERT INTO members (member_id,fleet_id,name,status,registered_at) VALUES
			(11,1,'Director','active',%[1]s),(12,1,'Member','active',%[1]s);
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_placements (member_id,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,backend,mux_server,coding_agent)
		VALUES (11,'main','@1','home',0,'left','%%11','tmux','/private/fixture','codex'),
		       (12,'main','@1','home',0,'right','%%12','tmux','/private/fixture','codex');
		INSERT INTO member_runs (run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,
			runtime_path,resolved_mode,status,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
		VALUES (21,12,1,11,'codex',%[2]s,lower(hex(zeroblob(32))),%[3]s,'approve-for-me','starting',1,'creator',1003,'creator','incomplete');
		INSERT INTO messages (message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text,preview_reserved_at) VALUES
			(51,11,12,%[1]s,'queued',%[1]s,'first',%[1]s),(52,11,12,%[1]s,'queued',%[1]s,'next',NULL);`,
		created, sqlite3.Quote(string(identityJSON)), sqlite3.Quote(paths.RunDir)))
	artifacts, err := artifact.CreateRunArtifacts(conn, 21, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { recoveryTestClose(t, artifacts) })
	descriptor, err := artifact.NewLaunchDescriptor(recoveryTestRun(t, conn), artifact.SpawnSpec{
		Argv: []string{"/bin/cat", "private fixture argument"}, Cwd: root, Environment: [][2]string{}, Size: artifact.TerminalSize{Rows: 24, Cols: 80},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := artifacts.WriteDescriptor(descriptor); err != nil {
		t.Fatal(err)
	}
	recoveryTestSQL(t, conn, `UPDATE member_runs SET owner_epoch=2,owner_kind='runner',owner_pid=1003,
		owner_start_identity='prior-runner',runner_pid=1003,runner_start_identity='prior-runner',status='running' WHERE run_id=21`)
	member, err := broker.GetMember(conn, 12, 1)
	if err != nil || member == nil {
		t.Fatalf("read recovery member placement: %v", err)
	}
	placement := member.Placement
	url := "sqlite:///" + path
	paneLock, err := panelock.TryAcquirePane(url, panelock.Target{Backend: placement.Backend, MuxSession: placement.MuxSession, MuxPaneID: placement.MuxPaneID})
	if err != nil || paneLock == nil {
		t.Fatalf("hold private pane lock: %v", err)
	}
	t.Cleanup(func() { recoveryTestClose(t, paneLock) })
	body, err := os.ReadFile(paths.Descriptor)
	if err != nil {
		t.Fatal(err)
	}
	return recoveryTestFixture{conn: conn, observer: observer, url: url, run: recoveryTestRun(t, conn), placement: placement,
		paneLock: paneLock, paths: paths, process: process.Identity, descriptor: string(body)}
}

func (f recoveryTestFixture) advance(t *testing.T, expected broker.RunRecord, commit bool) broker.RunRecord {
	t.Helper()
	tx, err := f.conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if !f.conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	}()
	current, err := advanceRecoveryOwner(f.conn, expected, f.process)
	if err != nil {
		t.Fatal(err)
	}
	if old := recoveryTestRun(t, f.observer); old.Owner() != expected.Owner() {
		t.Fatal("ownership advanced outside caller transaction")
	}
	if commit {
		if err := tx.Commit(); err != nil {
			t.Fatal(err)
		}
	}
	return current
}

func (f recoveryTestFixture) durable(t *testing.T) string {
	t.Helper()
	return recoveryTestText(t, f.observer, `SELECT json_array(owner_epoch,owner_kind,owner_pid,owner_start_identity,
		status,cleanup_state,ended_at,recovery_origin_status,cleanup_diagnostics_json,
		(SELECT mux_session FROM member_placements WHERE member_id=12),
		(SELECT count(*) FROM member_runtime_events WHERE run_id=21),
		(SELECT json_group_array(json_array(message_id,status_state,status_timestamp,preview_reserved_at))
		 FROM (SELECT * FROM messages ORDER BY message_id))) FROM member_runs WHERE run_id=21`)
}

func (f recoveryTestFixture) assertDescriptor(t *testing.T) {
	t.Helper()
	got, err := os.ReadFile(f.paths.Descriptor)
	if err != nil || string(got) != f.descriptor {
		t.Fatalf("private descriptor changed: got %d bytes, error=%v", len(got), err)
	}
}

func (f recoveryTestFixture) newHost(t *testing.T) *recoveryTestHost {
	now := time.Now()
	return &recoveryTestHost{t: t, now: now, deadline: now.Add(5 * time.Second), process: f.process,
		ownerEvidence: ProcessTerminated, health: RecoveryHealth{Reason: "unreachable fixture"}}
}

func (f recoveryTestFixture) recover(h *recoveryTestHost, run broker.RunRecord, placement broker.Placement) (RecoveryCompletion, error) {
	return RecoverMemberWithHeldPaneLock(f.conn, f.url, run, placement, h.deadline, f.paneLock, h)
}

type recoveryTestHost struct {
	t                 *testing.T
	now, deadline     time.Time
	process           host.ProcessIdentity
	ownerEvidence     ProcessEvidence
	health            RecoveryHealth
	beforeClaim       func()
	atCleanup         func(broker.RunRecord)
	incomplete        bool
	probed, claimed   bool
	cleaned, unlinked bool
}

func (h *recoveryTestHost) Now() time.Time  { return h.now }
func (*recoveryTestHost) WallStamp() string { return recoveryTestStamp }

func (h *recoveryTestHost) CurrentProcess() (host.ProcessIdentity, error) {
	h.claimed = true
	if h.beforeClaim != nil {
		h.beforeClaim()
	}
	return h.process, nil
}

func (h *recoveryTestHost) ProcessEvidence(process host.ProcessIdentity, deadline time.Time) (ProcessEvidence, error) {
	h.t.Helper()
	if !deadline.Equal(h.deadline) || process.PID != 1003 || process.StartIdentity != "prior-runner" {
		h.t.Fatalf("owner probe target=%+v deadline=%v, want recorded runner and original deadline", process, deadline)
	}
	h.probed = true
	return h.ownerEvidence, nil
}

func (h *recoveryTestHost) Health(run broker.RunRecord, deadline time.Time) (RecoveryHealth, error) {
	h.t.Helper()
	if !deadline.Equal(h.deadline) || run.RunID != 21 || run.OwnerEpoch != 2 {
		h.t.Fatalf("health probe run=%d epoch=%d deadline=%v", run.RunID, run.OwnerEpoch, deadline)
	}
	h.probed = true
	return h.health, nil
}

func (h *recoveryTestHost) CleanupOwned(run broker.RunRecord, deadlines ShutdownDeadlines) (ShutdownOutcome, error) {
	h.t.Helper()
	for _, deadline := range []time.Time{deadlines.ChildDeadline(), deadlines.DisplayDeadline(), deadlines.StorageDeadline()} {
		if deadline.After(h.deadline) {
			h.t.Fatalf("cleanup deadline %v renewed caller deadline %v", deadline, h.deadline)
		}
	}
	h.cleaned = true
	if h.atCleanup != nil {
		h.atCleanup(run)
	}
	if h.incomplete {
		return NewShutdownOutcome(nil, []string{"fixture cleanup incomplete"}), nil
	}
	return ShutdownOutcome{}, errors.New("unexpected descendant cleanup")
}

func (h *recoveryTestHost) UnlinkDescriptor(path string, deadline time.Time) error {
	h.unlinked = true
	return fmt.Errorf("unexpected descriptor unlink %s at %v", path, deadline)
}

func recoveryTestOpen(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { recoveryTestClose(t, conn) })
	return conn
}

func recoveryTestRun(t *testing.T, conn *sqlite3.Conn) broker.RunRecord {
	t.Helper()
	run, err := broker.GetRun(conn, 21)
	if err != nil {
		t.Fatal(err)
	}
	return run
}

func recoveryTestText(t *testing.T, conn *sqlite3.Conn, query string) string {
	t.Helper()
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer recoveryTestClose(t, stmt)
	if !stmt.Step() {
		t.Fatalf("query %q returned no rows: %v", query, stmt.Err())
	}
	return stmt.ColumnText(0)
}

func recoveryTestClose(t *testing.T, closer io.Closer) {
	t.Helper()
	if err := closer.Close(); err != nil {
		t.Error(err)
	}
}

func recoveryTestSQL(t *testing.T, conn *sqlite3.Conn, query string) {
	t.Helper()
	if err := conn.Exec(query); err != nil {
		t.Fatal(err)
	}
}

func recoveryTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("recovery error=%v, want %q", err, want)
	}
}
