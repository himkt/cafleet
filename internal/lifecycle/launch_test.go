package lifecycle

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/ncruces/go-sqlite3"
)

const launchTestStamp = "2026-01-01T00:00:00Z"

func TestCreateRegisteredPublishesPlacementBeforeStartingAndAcceptsFastExit(t *testing.T) {
	fixture := newLaunchTestFixture(t)
	fixture.host.mode = "fast exit"
	outcome, err := fixture.create(fixture.prepare)
	if err != nil {
		t.Fatal(err)
	}
	fixture.checkActions(t, "split", "prepare", "start")
	if outcome.Run.Status != "exited" || outcome.Run.ExitCode == nil || *outcome.Run.ExitCode != 7 ||
		outcome.Run.MemberID != outcome.Member.MemberID || outcome.Run.ChildPID == nil ||
		*outcome.Run.ChildPID != int64(outcome.Started.Child.PID) {
		t.Fatalf("launch outcome = %+v; want verified native startup followed by exit 7", outcome)
	}
	fixture.host.checkPlacement(t, outcome.Placement)
	saved, err := broker.GetRun(fixture.host.conn, outcome.Run.RunID)
	if err != nil || !reflect.DeepEqual(saved, outcome.Run) {
		t.Fatalf("persisted run = %+v, %v; want %+v", saved, err, outcome.Run)
	}
	pendingCheckSnapshot(t, fixture.host.conn, pendingSnapshot{members: 2, placements: 2, runs: 1, ordinal: 5, sequence: 1})
	fixture.checkDescriptorRemoved(t)
}

func TestCreateRegisteredCompensatesCommittedRegistrationBeforePaneLaunch(t *testing.T) {
	for _, name := range []string{"preparation refused", "existing descriptor differs"} {
		t.Run(name, func(t *testing.T) {
			fixture := newLaunchTestFixture(t)
			want := "preparation refused"
			if name == "existing descriptor differs" {
				want = "pending launch descriptor differs from prepared inputs"
			}
			_, err := fixture.create(func(conn *sqlite3.Conn, pending *PendingRegistration) (*artifact.RunArtifacts, artifact.SpawnSpec, error) {
				artifacts, spawn, err := fixture.prepare(conn, pending)
				if err != nil {
					return nil, artifact.SpawnSpec{}, err
				}
				if name == "preparation refused" {
					return nil, artifact.SpawnSpec{}, errors.New("preparation refused")
				}
				other := spawn
				other.Argv = append(slices.Clone(spawn.Argv), "different assignment")
				run, err := broker.GetRun(conn, pending.Run.RunID)
				if err != nil {
					return nil, artifact.SpawnSpec{}, err
				}
				descriptor, err := artifact.NewLaunchDescriptor(run, other)
				if err != nil {
					return nil, artifact.SpawnSpec{}, err
				}
				if err := artifacts.WriteDescriptor(descriptor); err != nil {
					return nil, artifact.SpawnSpec{}, err
				}
				return artifacts, spawn, nil
			})
			launchTestError(t, err, want)
			fixture.checkActions(t)
			fixture.checkFailed(t, "complete", []string{}, false)
		})
	}
}

func TestCreateRegisteredRetiresCommittedRunWhenStartupBudgetExpires(t *testing.T) {
	for _, deny := range []bool{false, true} {
		name := "retire registered run"
		if deny {
			name = "retirement denied"
		}
		t.Run(name, func(t *testing.T) {
			fixture := newLaunchTestFixture(t)
			paths, err := artifact.ForRun(fixture.settings.DatabaseIdentity, 1)
			if err != nil {
				t.Fatal(err)
			}
			fixture.host.paths = paths
			fixture.host.now = fixture.host.deadline.Add(time.Nanosecond)
			if deny {
				pendingExec(t, fixture.conn, `CREATE TRIGGER reject_retirement BEFORE UPDATE OF status ON member_runs
					WHEN NEW.status='failed' BEGIN SELECT RAISE(ABORT,'pending run rollback failure'); END`)
			}
			_, err = fixture.create(func(*sqlite3.Conn, *PendingRegistration) (*artifact.RunArtifacts, artifact.SpawnSpec, error) {
				t.Fatal("expired startup prepared artifacts")
				return nil, artifact.SpawnSpec{}, errors.New("unexpected preparation after startup deadline")
			})
			launchTestError(t, err, "operation exceeded its deadline")
			fixture.checkActions(t)
			if !deny {
				fixture.checkFailed(t, "complete", []string{}, false)
				return
			}
			if err == nil || !strings.Contains(err.Error(), "rolling back pending run 1 failed:") ||
				!strings.Contains(err.Error(), "pending run rollback failure") {
				t.Fatalf("launch error = %v; want the original deadline error and failed rollback diagnostic", err)
			}
			run, err := broker.GetRun(fixture.host.conn, 1)
			if err != nil || run.Status != "starting" || run.OwnerKind != "creator" || run.ChildPID != nil {
				t.Fatalf("run after denied compensation = %+v, %v; want original creator-owned starting run", run, err)
			}
			pendingCheckSnapshot(t, fixture.host.conn, pendingSnapshot{members: 2, placements: 2, runs: 1, ordinal: 5, sequence: 1})
			fixture.checkDescriptorRemoved(t)
		})
	}
}

func TestCreateRegisteredRefusesUnverifiedOwnershipAndCompensates(t *testing.T) {
	for _, tc := range []struct {
		mode, primary string
		started       bool
	}{
		{"stale prepared epoch", "identity mismatch", false},
		{"wrong prepared runner", "prepared owner or child state mismatch", false},
		{"placement publication denied", "publication rejected", false},
		{"wrong started child", "matching completed native spawn", true},
		{"replaced descriptor", "descriptor identity changed before unlink", true},
	} {
		t.Run(tc.mode, func(t *testing.T) {
			fixture := newLaunchTestFixture(t)
			fixture.host.mode = tc.mode
			_, err := fixture.create(fixture.prepare)
			launchTestError(t, err, tc.primary)
			actions := []string{"split", "prepare"}
			if tc.started {
				actions = append(actions, "start")
			}
			fixture.checkActions(t, append(actions, "shutdown", "close", "restore")...)
			fixture.checkFailed(t, "complete", []string{}, tc.started)
		})
	}
}

func TestCreateRegisteredPreservesPrimaryErrorAndCleanupEvidence(t *testing.T) {
	t.Run("lost start reply and failed cleanup", func(t *testing.T) {
		fixture := newLaunchTestFixture(t)
		fixture.host.mode = "lost reply"
		_, err := fixture.create(fixture.prepare)
		const want = "lost reply\nshutdown failed\nclose failed"
		if err == nil || err.Error() != want {
			t.Fatalf("launch error = %v; want %q", err, want)
		}
		fixture.checkActions(t, "split", "prepare", "start", "shutdown", "close")
		fixture.checkFailed(t, "incomplete", []string{"shutdown failed", "close failed"}, true)
	})
	t.Run("pane closed but restoration failed", func(t *testing.T) {
		fixture := newLaunchTestFixture(t)
		fixture.host.mode = "restore failed"
		_, err := fixture.create(fixture.prepare)
		const want = "start rejected\npane %9 was closed; layout restoration failed: restore denied"
		if err == nil || err.Error() != want {
			t.Fatalf("launch error = %v; want %q", err, want)
		}
		fixture.checkActions(t, "split", "prepare", "start", "shutdown", "close", "restore")
		fixture.checkFailed(t, "complete", []string{}, true)
	})
	t.Run("split may have created an unidentified pane", func(t *testing.T) {
		fixture := newLaunchTestFixture(t)
		fixture.host.mode = "unknown pane"
		_, err := fixture.create(fixture.prepare)
		launchTestError(t, err, "split reply lost")
		fixture.checkActions(t, "split")
		fixture.checkFailed(t, "incomplete", []string{"pane ID unknown; pane cleanup unconfirmed"}, false)
	})
}

func TestCreateRegisteredCompensatesStartedResourcesBeforeRepanicking(t *testing.T) {
	fixture := newLaunchTestFixture(t)
	fixture.host.mode = "spawn panic"
	var failure any
	func() {
		defer func() { failure = recover() }()
		_, _ = fixture.create(fixture.prepare)
	}()
	if failure != "spawn panic" {
		t.Fatalf("recovered %v; want original spawn panic", failure)
	}
	fixture.checkActions(t, "split", "prepare", "start", "shutdown", "close", "restore")
	fixture.checkFailed(t, "complete", []string{}, true)
}

type launchTestFixture struct {
	conn     *sqlite3.Conn
	member   PendingMemberSpec
	settings RunSettings
	host     *launchTestHost
}

func newLaunchTestFixture(t *testing.T) launchTestFixture {
	t.Helper()
	conn, path, member, settings := pendingFixture(t)
	now := time.Now()
	host := &launchTestHost{
		t: t, conn: pendingOpen(t, path), now: now, deadline: now.Add(10 * time.Second), windowName: member.WindowName,
		pane: mux.SpawnedPane{PaneID: "%9", WindowID: "@4"}, runner: host.ProcessIdentity{PID: 401, StartIdentity: "runner-start"},
		child: host.ProcessIdentity{PID: 402, StartIdentity: "child-start"},
		spawn: artifact.SpawnSpec{
			Argv: []string{"codex", "--model", "example model", "private assignment"}, Cwd: filepath.Dir(path),
			Environment: [][2]string{{"FIXTURE_VALUE", "two words"}}, Size: artifact.TerminalSize{Rows: 24, Cols: 80},
		},
	}
	return launchTestFixture{conn: conn, member: member, settings: settings, host: host}
}

func (f launchTestFixture) create(prepare func(*sqlite3.Conn, *PendingRegistration) (*artifact.RunArtifacts, artifact.SpawnSpec, error)) (LaunchOutcome, error) {
	return CreateRegistered(f.conn, f.member, f.settings, prepare, f.host, f.host.deadline)
}

func (f launchTestFixture) prepare(conn *sqlite3.Conn, pending *PendingRegistration) (*artifact.RunArtifacts, artifact.SpawnSpec, error) {
	f.host.t.Helper()
	run, err := broker.GetRun(f.host.conn, pending.Run.RunID)
	if err != nil || run.Status != "starting" || run.OwnerKind != "creator" || run.OwnerEpoch != 1 {
		f.host.t.Fatalf("prepare saw run %+v, %v; want committed creator-owned starting run", run, err)
	}
	artifacts, err := artifact.CreateRunArtifacts(conn, run.RunID, f.host.deadline)
	if err != nil {
		return nil, artifact.SpawnSpec{}, err
	}
	f.host.paths = artifacts.Paths
	return artifacts, f.host.spawn, nil
}

func (f launchTestFixture) checkActions(t *testing.T, want ...string) {
	t.Helper()
	if !slices.Equal(f.host.actions, want) {
		t.Fatalf("launch actions = %q; want %q", f.host.actions, want)
	}
}

func (f launchTestFixture) checkDescriptorRemoved(t *testing.T) {
	t.Helper()
	if _, err := os.Lstat(f.host.paths.Descriptor); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("descriptor at %s after launch: %v; want it removed", f.host.paths.Descriptor, err)
	}
}

func (f launchTestFixture) checkFailed(t *testing.T, cleanup string, diagnostics []string, childSeen bool) {
	t.Helper()
	pendingCheckSnapshot(t, f.host.conn, pendingSnapshot{members: 2, placements: 1, runs: 1, ordinal: 5, sequence: 1})
	run, err := broker.GetRun(f.host.conn, 1)
	if err != nil || run.Status != "failed" || string(run.CleanupState) != cleanup || run.EndedAt == nil ||
		(run.ChildPID != nil) != childSeen {
		t.Fatalf("failed run = %+v, %v; want ended failed run with %s cleanup and child present = %t", run, err, cleanup, childSeen)
	}
	var notes []string
	if err := json.Unmarshal(run.CleanupDiagnosticsJSON, &notes); err != nil || !reflect.DeepEqual(notes, diagnostics) {
		t.Fatalf("persisted cleanup diagnostics = %q, %v; want %q", run.CleanupDiagnosticsJSON, err, diagnostics)
	}
	stmt, _, err := f.host.conn.Prepare("SELECT status FROM members WHERE member_id=2")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() || stmt.ColumnText(0) != "deregistered" {
		t.Fatalf("pending member remained active or missing: %v", stmt.Err())
	}
	f.checkDescriptorRemoved(t)
}

type launchTestHost struct {
	t             *testing.T
	conn          *sqlite3.Conn
	now, deadline time.Time
	mode          string
	windowName    string
	actions       []string
	paths         artifact.Paths
	spawn         artifact.SpawnSpec
	pane          mux.SpawnedPane
	runner, child host.ProcessIdentity
	replacement   os.FileInfo
	cleanupLimit  time.Time
}

func (h *launchTestHost) Now() time.Time    { return h.now }
func (h *launchTestHost) WallStamp() string { return launchTestStamp }
func (h *launchTestHost) CurrentExecutable() (string, error) {
	return "/private/absolute cafleet", nil
}

func (h *launchTestHost) SplitRunner(name string, argv []string, deadline time.Time) (mux.SpawnedPane, error) {
	h.t.Helper()
	h.actions = append(h.actions, "split")
	h.checkStartupDeadline(deadline)
	path, err := filepath.EvalSymlinks(h.conn.Filename("main").Database())
	if err != nil {
		h.t.Fatal(err)
	}
	want := []string{"/private/absolute cafleet", "--database-url", "sqlite:///" + path, "__member-run", "--descriptor", h.paths.Descriptor}
	if name != "2 - worker" || !slices.Equal(argv, want) {
		h.t.Fatalf("split pane %q argv %q; want pane %q argv %q", name, argv, "2 - worker", want)
	}
	info, err := os.Stat(h.paths.Descriptor)
	if err != nil || info.Mode().Perm() != 0600 {
		h.t.Fatalf("private descriptor metadata = %v, %v", info, err)
	}
	descriptor, err := artifact.LoadDescriptor(h.conn, h.paths.Descriptor)
	if err != nil || descriptor.Identity.RunID != 1 || !reflect.DeepEqual(descriptor.Spawn, h.spawn) {
		h.t.Fatalf("descriptor before pane split = %+v, %v; want registered run and literal spawn specification", descriptor, err)
	}
	if h.mode == "unknown pane" {
		return mux.SpawnedPane{}, &mux.Error{Message: "split reply lost", Cleanup: &mux.PaneCleanup{Kind: mux.CleanupUnknown}}
	}
	return h.pane, nil
}

func (h *launchTestHost) WaitPrepared(descriptor artifact.LaunchDescriptor, deadline time.Time) (Prepared, error) {
	h.t.Helper()
	h.actions = append(h.actions, "prepare")
	h.checkStartupDeadline(deadline)
	run, err := broker.GetRun(h.conn, descriptor.Identity.RunID)
	if err != nil || run.Status != "starting" || run.OwnerKind != "creator" || run.ChildPID != nil {
		h.t.Fatalf("run before prepared reply = %+v, %v", run, err)
	}
	pendingExec(h.t, h.conn, `UPDATE member_runs
		SET owner_epoch=2, owner_kind='runner', owner_pid=401, owner_start_identity='runner-start',
		    runner_pid=401, runner_start_identity='runner-start' WHERE run_id=1`)
	if h.mode == "placement publication denied" {
		pendingExec(h.t, h.conn, `CREATE TRIGGER reject_placement BEFORE UPDATE OF mux_pane_id ON member_placements
			BEGIN SELECT RAISE(ABORT,'publication rejected'); END`)
	}
	prepared := Prepared{Identity: descriptor.Identity, Runner: h.runner}
	if h.mode != "stale prepared epoch" {
		prepared.Identity.OwnerEpoch = 2
	}
	if h.mode == "wrong prepared runner" {
		prepared.Runner.StartIdentity = "mismatched-runner-generation"
	}
	return prepared, nil
}

func (h *launchTestHost) Start(prepared Prepared, placement broker.Placement, deadline time.Time) (Started, error) {
	h.t.Helper()
	h.actions = append(h.actions, "start")
	h.checkStartupDeadline(deadline)
	h.checkPlacement(h.t, placement)
	run, err := broker.GetRun(h.conn, prepared.Identity.RunID)
	if err != nil || run.Status != "prepared" || run.LastHealthAt == nil || *run.LastHealthAt != launchTestStamp ||
		run.ChildPID != nil || prepared.Runner != h.runner {
		h.t.Fatalf("run at start = %+v, %v; want committed prepared state", run, err)
	}
	member, err := broker.GetMember(h.conn, run.MemberID, run.FleetID)
	if err != nil || member == nil || !reflect.DeepEqual(member.Placement, placement) {
		h.t.Fatalf("independently read member at start = %+v, %v; want committed placement %+v", member, err, placement)
	}
	pendingExec(h.t, h.conn, `UPDATE member_runs SET status='running',child_pid=402,child_start_identity='child-start',
		started_at='2026-01-01T00:00:00Z' WHERE run_id=1`)
	result := Started{Identity: prepared.Identity, Runner: h.runner, Child: h.child}
	switch h.mode {
	case "fast exit":
		pendingExec(h.t, h.conn, `UPDATE member_runs SET status='exited',exit_code=7,
			ended_at='2026-01-01T00:00:00Z' WHERE run_id=1`)
	case "wrong started child":
		result.Child.StartIdentity = "mismatched-child-generation"
	case "lost reply":
		return Started{}, errors.New("lost reply")
	case "restore failed":
		return Started{}, errors.New("start rejected")
	case "replaced descriptor":
		h.replaceDescriptor()
	case "spawn panic":
		panic("spawn panic")
	default:
		h.t.Fatalf("unexpected start in case %q", h.mode)
	}
	return result, nil
}

func (h *launchTestHost) ShutdownOwned(run broker.RunRecord, deadlines ShutdownDeadlines) (ShutdownOutcome, error) {
	h.t.Helper()
	h.actions = append(h.actions, "shutdown")
	h.cleanupLimit = deadlines.StorageDeadline()
	if run.OwnerKind != "runner" || run.OwnerEpoch != 2 || run.OwnerPID != int64(h.runner.PID) ||
		run.OwnerStartIdentity != h.runner.StartIdentity || !h.cleanupLimit.After(h.now) {
		h.t.Fatalf("compensation received run %+v, storage deadline %v", run, h.cleanupLimit)
	}
	if h.mode == "placement publication denied" {
		member, err := broker.GetMember(h.conn, run.MemberID, run.FleetID)
		if run.Status != "starting" || err != nil || member == nil || member.Placement.MuxPaneID != nil {
			h.t.Fatalf("failed publication left prepared status or concrete placement visible: %+v, %+v, %v", run, member, err)
		}
	}
	if h.mode == "lost reply" {
		return ShutdownOutcome{}, errors.New("shutdown failed")
	}
	if h.mode == "replaced descriptor" {
		current, err := os.Stat(h.paths.Descriptor)
		if err != nil || !os.SameFile(current, h.replacement) {
			h.t.Fatalf("replacement descriptor disappeared before owned shutdown: %v", err)
		}
		if err := os.Rename(h.paths.Descriptor+".original", h.paths.Descriptor); err != nil {
			h.t.Fatal(err)
		}
	}
	return NewShutdownOutcome(nil, nil), nil
}

func (h *launchTestHost) ClosePane(pane mux.SpawnedPane, deadline time.Time) error {
	h.t.Helper()
	h.actions = append(h.actions, "close")
	h.checkCleanupPane(pane, deadline)
	if h.mode == "lost reply" {
		return errors.New("close failed")
	}
	return nil
}

func (h *launchTestHost) RestoreLayoutAfterClose(pane mux.SpawnedPane, deadline time.Time) error {
	h.t.Helper()
	h.actions = append(h.actions, "restore")
	h.checkCleanupPane(pane, deadline)
	if h.mode == "restore failed" {
		return errors.New("restore denied")
	}
	return nil
}

func (h *launchTestHost) checkCleanupPane(pane mux.SpawnedPane, deadline time.Time) {
	h.t.Helper()
	if pane != h.pane || !deadline.Equal(h.cleanupLimit) {
		h.t.Fatalf("cleanup target = %+v at %v; want owned pane %+v and fixed deadline %v", pane, deadline, h.pane, h.cleanupLimit)
	}
}

func (h *launchTestHost) checkStartupDeadline(deadline time.Time) {
	h.t.Helper()
	if !deadline.Equal(h.deadline) {
		h.t.Fatalf("startup deadline = %v; want original deadline %v", deadline, h.deadline)
	}
}

func (h *launchTestHost) checkPlacement(t *testing.T, placement broker.Placement) {
	t.Helper()
	if placement.MuxPaneID == nil || *placement.MuxPaneID != h.pane.PaneID ||
		placement.MuxWindowID == nil || *placement.MuxWindowID != h.pane.WindowID ||
		placement.MuxWindowName == nil || *placement.MuxWindowName != h.windowName ||
		placement.WindowOrdinal != 5 || placement.MuxSession != "main" {
		t.Fatalf("published placement = %+v; want pane %+v and window %q in session main", placement, h.pane, h.windowName)
	}
}

func (h *launchTestHost) replaceDescriptor() {
	h.t.Helper()
	path := h.paths.Descriptor
	original, err := os.ReadFile(path)
	if err != nil {
		h.t.Fatal(err)
	}
	if err := os.Rename(path, path+".original"); err != nil {
		h.t.Fatal(err)
	}
	if err := os.WriteFile(path, original, 0600); err != nil {
		h.t.Fatal(err)
	}
	h.replacement, err = os.Stat(path)
	if err != nil {
		h.t.Fatal(err)
	}
}

func launchTestError(t *testing.T, err error, wantPrimary string) {
	t.Helper()
	if err == nil {
		t.Fatal("launch unexpectedly succeeded")
	}
	primary, _, _ := strings.Cut(err.Error(), "\n")
	if !strings.Contains(primary, wantPrimary) {
		t.Errorf("primary launch error = %q; want %q", primary, wantPrimary)
	}
}
