package cli

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet"
	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const memberCreateTestServer = "/private/mux fixture"

func TestMemberCreateValidatesOptionsAndBodyBeforeTakingLayoutLock(t *testing.T) {
	fixture := memberCreateTestSetup(t, false)
	lock, err := panelock.TryAcquireLayout(fixture.url, fixture.fleet.FleetID)
	if err != nil || lock == nil {
		t.Fatalf("acquire fixture layout lock: %v", err)
	}
	t.Cleanup(func() { lock.Close() })
	for _, tc := range []struct {
		name, effort, mode, body, want string
		fleetID                        int64
	}{
		{"fleet first", "bad", "bad", " ", "fleet '99' not found", 99},
		{"effort before policy", "bad", "bad", " ", "--effort for", fixture.fleet.FleetID},
		{"policy before body", "high", "bad", " ", "--permission-mode for", fixture.fleet.FleetID},
		{"body before layout", "high", "default", " ", "text may not be empty", fixture.fleet.FleetID},
		{"valid input reaches layout", "high", "default", "{oops", "layout remained busy", fixture.fleet.FleetID},
	} {
		t.Run(tc.name, func(t *testing.T) {
			args := fixture.args()
			args.FleetID, args.Effort, args.PermissionMode, args.Prompt = tc.fleetID, &tc.effort, &tc.mode, &tc.body
			var out bytes.Buffer
			err := fixture.create(args, nil, &out, io.Discard)
			memberCreateTestError(t, err, tc.want)
			if out.Len() != 0 {
				t.Fatalf("refused create emitted %q", out.String())
			}
			fixture.checkRegistry(t, 1, 0, 0)
			if _, err := os.Stat(filepath.Join(filepath.Dir(fixture.path), ".cafleet-runs")); !errors.Is(err, os.ErrNotExist) {
				t.Fatalf("refused create left run artifacts: %v", err)
			}
		})
	}
}

func TestMemberCreateRefusesMissingOrPendingDirectorBeforeProbing(t *testing.T) {
	for _, tc := range []struct{ name, change, want string }{
		{"pending", "UPDATE member_placements SET mux_window_id=NULL,mux_window_name=NULL,mux_pane_id=NULL WHERE member_id=1", "fleet layout is missing its Director window"},
		{"missing", "DELETE FROM member_placements WHERE member_id=1", "fleet 1 has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := memberCreateTestSetup(t, false)
			memberCreateTestExec(t, fixture.conn, tc.change)
			err := fixture.create(fixture.args(), nil, io.Discard, io.Discard)
			if err == nil || err.Error() != tc.want {
				t.Fatalf("missing placement error = %v; want %q", err, tc.want)
			}
			fixture.checkRegistry(t, 1, 0, 0)
		})
	}
}

func TestMemberCreateSelectsVerifiedOverflowAndCompensatesStartupFailure(t *testing.T) {
	fixture := memberCreateTestSetup(t, false)
	fixture.addWorker(t, 0, "@1", "main", "%2")
	fixture.addWorker(t, 1, "@7", "first overflow", "%10")
	fixture.addWorker(t, 4, "@9", "kept window name", "%12")
	fixture.addWorker(t, 4, "@9", "kept window name", "%13")
	fixture.addWorker(t, 4, "@9", "kept window name", "%14")
	memberCreateTestExec(t, fixture.conn, "UPDATE fleets SET last_window_ordinal=7")
	runner := memberCreateTestMux(t,
		memberCreateTestLayout("%0", "@1", "%0|0|0|60|25|25\n%2|61|0|59|25|25\n"),
		memberCreateTestLayout("%10", "@7", "%10|0|0|60|51|51\n%99|61|0|59|51|51\n"),
		memberCreateTestLayout("%12", "@9", "%13|0|26|60|25|51\n%14|61|0|59|51|51\n%12|0|0|60|25|51\n"),
	)
	launch := fixture.allowLaunch(t, runner, backend.Claude)
	launch.splitError = errors.New("fixture pane spawn refused")
	args := fixture.args()
	args.Model, args.Effort = new("sonnet"), new("high")
	const body = "  雪 {member_id} {\"state\":\"ready\"}\n\n"
	bodyFile := filepath.Join(fixture.home, "body file.txt")
	if err := os.WriteFile(bodyFile, []byte(body), 0600); err != nil {
		t.Fatal(err)
	}
	args.Prompt, args.File = nil, &bodyFile
	var out bytes.Buffer
	err := fixture.create(args, &fixture.url, &out, io.Discard)
	memberCreateTestError(t, err, "fixture pane spawn refused")
	if out.Len() != 0 || !slices.Equal(launch.actions, []string{"split"}) {
		t.Fatalf("failed startup emitted %q with actions %v; want only the refused split", out.String(), launch.actions)
	}
	target, ok := launch.target.(mux.ColumnTarget)
	if !ok || target.Session != "main" || target.WindowID != "@9" || target.DirectorPane != nil ||
		target.Split != (mux.ColumnSplit{Direction: mux.SplitBelow, Anchor: "%14"}) ||
		!slices.Equal(target.ManagedPanes, []string{"%12", "%13", "%14"}) {
		t.Fatalf("selected target = %+v; want the verified right stack of @9", launch.target)
	}
	if launch.placement.WindowOrdinal != 4 || launch.placement.ColumnSide != "right" ||
		launch.run.Backend != "claude" || launch.run.Status != "starting" {
		t.Fatalf("pending placement or starting run mismatch: %+v, %+v", launch.placement, launch.run)
	}
	prompt := memberCreateTestPrompt(launch.run, fixture.canonicalURL(t), body)
	argv := launch.descriptor.Spawn.Argv
	wantSuffix := []string{"--name", "7 - worker", "--model", "sonnet", "--effort", "high", prompt}
	if len(argv) < len(wantSuffix)+1 || argv[0] != "/private/bin/claude" || !slices.Equal(argv[len(argv)-len(wantSuffix):], wantSuffix) {
		t.Fatalf("native argv = %q; want exact suffix %q", argv, wantSuffix)
	}
	if want := [][2]string{{"CLAUDE_CONFIG_DIR", fixture.home}}; !slices.Equal(launch.descriptor.Spawn.Environment, want) {
		t.Fatalf("forwarded environment = %q; want %q", launch.descriptor.Spawn.Environment, want)
	}
	run, err := broker.GetRun(fixture.conn, launch.run.RunID)
	if err != nil || run.Status != "failed" || run.CleanupState != "complete" {
		t.Fatalf("persisted failed launch = %+v, %v", run, err)
	}
	if fixture.scalar(t, "SELECT count(*) FROM members WHERE name='worker' AND status='deregistered'") != 1 ||
		fixture.scalar(t, "SELECT count(*) FROM member_placements WHERE member_id=7") != 0 {
		t.Fatal("startup compensation did not retire worker and placement")
	}
	fixture.checkRegistry(t, 7, 1, 7)
	if _, err := os.Lstat(launch.descriptorPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("failed startup retained descriptor: %v", err)
	}
}

func TestMemberCreateVerifiesLaterWindowsBeforeUsingEarlierSlot(t *testing.T) {
	fixture := memberCreateTestSetup(t, false)
	fixture.addWorker(t, 1, "@7", "broken later window", "%10")
	memberCreateTestExec(t, fixture.conn, "UPDATE fleets SET last_window_ordinal=1")
	runner := memberCreateTestMux(t,
		memberCreateTestLayout("%0", "@1", "%0|0|0|120|51|51\n"),
		memberCreateTestLayout("%10", "@7", "%99|0|0|120|51|51\n"),
	)
	fixture.allowLaunch(t, runner, backend.Claude)
	fixture.inputs.launchHost = nil
	fixture.inputs.probeVersion = nil
	var out bytes.Buffer
	err := fixture.create(fixture.args(), &fixture.url, &out, io.Discard)
	memberCreateTestError(t, err, "window broken later window (ordinal 1) of fleet 1 cannot be verified")
	memberCreateTestError(t, err, "cafleet member delete MEMBER_ID --database-url")
	memberCreateTestError(t, err, "'"+strings.ReplaceAll(fixture.url, "'", "'\\''")+"'")
	if out.Len() != 0 {
		t.Fatalf("invalid later window emitted %q", out.String())
	}
	fixture.checkRegistry(t, 2, 0, 1)
}

func TestMemberCreateAllocatesNewWindowAndReleasesLayoutBeforeOutput(t *testing.T) {
	fixture := memberCreateTestSetup(t, true)
	fixture.addWorker(t, 0, "@1", "main", "%2")
	memberCreateTestExec(t, fixture.conn, "UPDATE fleets SET last_window_ordinal=7")
	runner := memberCreateTestMux(t, memberCreateTestLayout("%0", "@1", "%0|0|0|60|25|25\n%2|61|0|59|25|25\n"))
	launch := fixture.allowLaunch(t, runner, backend.Codex)
	fixture.inputs.probeVersion = func(string, string, time.Time) (string, error) {
		return "", errors.New("fixture version probe failed")
	}
	launch.wantVersion = nil
	args := fixture.args()
	args.CodingAgent, args.JSON = new("codex"), true
	args.Prompt = new("literal startup body")
	var out, warning bytes.Buffer
	err := fixture.create(args, &fixture.url, fixture.unlockedWriter(t, &out), fixture.unlockedWriter(t, &warning))
	if err != nil {
		t.Fatal(err)
	}
	if want := (mux.NewWindowTarget{Session: "main", WindowName: "cafleet-1-8"}); launch.target != want {
		t.Fatalf("overflow target = %+v; want %+v", launch.target, want)
	}
	if launch.placement.WindowOrdinal != 8 || launch.placement.ColumnSide != "left" ||
		!slices.Equal(launch.actions, []string{"split", "prepare", "start"}) {
		t.Fatalf("overflow launch = %+v; actions %q", launch.placement, launch.actions)
	}
	argv := launch.descriptor.Spawn.Argv
	if len(argv) == 0 || argv[len(argv)-1] != memberCreateTestPrompt(launch.run, "default", *args.Prompt) {
		t.Fatalf("default database startup argv = %q", argv)
	}
	if warning.String() != "Warning: native version unavailable for codex: fixture version probe failed.\n" {
		t.Fatalf("warning = %q; want native warning with a newline", warning.String())
	}
	var output struct {
		MemberID  int64                `json:"member_id"`
		Status    string               `json:"status"`
		Placement memberPlacementJSON  `json:"placement"`
		Runtime   *runtimeSnapshotJSON `json:"runtime"`
	}
	if err := json.Unmarshal(out.Bytes(), &output); err != nil || output.MemberID != 3 || output.Status != "active" ||
		output.Placement.MuxPaneID == nil || *output.Placement.MuxPaneID != "%9" ||
		output.Placement.MuxWindowName == nil || *output.Placement.MuxWindowName != "cafleet-1-8" || output.Runtime == nil {
		t.Fatalf("member create output = %s; error %v", out.Bytes(), err)
	}
	fixture.checkRegistry(t, 3, 1, 8)
}

type memberCreateTestFixture struct {
	t               *testing.T
	conn            *sqlite3.Conn
	home, path, url string
	fleet           broker.CreatedFleet
	inputs          memberCreateHost
}

func memberCreateTestSetup(t *testing.T, useDefault bool) *memberCreateTestFixture {
	t.Helper()
	prefix := "mc '"
	if useDefault {
		prefix = "m"
	}
	home, err := os.MkdirTemp("/tmp", prefix)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(home); err != nil {
			t.Error(err)
		}
	})
	t.Setenv("HOME", home)
	t.Setenv("CLAUDE_CONFIG_DIR", home)
	t.Setenv("CODEX_HOME", home)
	path := filepath.Join(home, "private database.db")
	if useDefault {
		path = filepath.Join(home, ".local", "share", "cafleet", "cafleet_"+cafleet.Version+".db")
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	fleet, err := broker.RegisterFleet(conn, "fixture fleet", func(*sqlite3.Conn, int64) (broker.Placement, error) {
		return broker.Placement{
			Backend: "tmux", MuxSession: "main", CodingAgent: "claude", MuxServer: memberCreateTestServer,
			MuxWindowID: new("@1"), MuxWindowName: new("main"), MuxPaneID: new("%0"), ColumnSide: "left",
		}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return &memberCreateTestFixture{t: t, conn: conn, home: home, path: path, url: "sqlite:///" + path, fleet: fleet}
}

func (f *memberCreateTestFixture) args() memberCreateArgs {
	return memberCreateArgs{FleetID: f.fleet.FleetID, Name: "worker", Description: "test worker", Prompt: new("start work")}
}

func (f *memberCreateTestFixture) create(args memberCreateArgs, explicit *string, out, warning io.Writer) error {
	return createMemberWithInput(f.conn, args, 50*time.Millisecond, explicit, os.Stdin, out, warning, f.inputs)
}

func (f *memberCreateTestFixture) addWorker(t *testing.T, ordinal int64, window, name, pane string) {
	t.Helper()
	_, _, err := broker.RegisterMemberRows(f.conn, f.fleet.FleetID, "existing "+pane, "", broker.Placement{
		Backend: "tmux", MuxSession: "main", CodingAgent: "claude", MuxServer: memberCreateTestServer,
		MuxWindowID: &window, MuxWindowName: &name, MuxPaneID: &pane, WindowOrdinal: ordinal, ColumnSide: "left",
	})
	if err != nil {
		t.Fatal(err)
	}
}

func (f *memberCreateTestFixture) canonicalURL(t *testing.T) string {
	t.Helper()
	path, err := filepath.EvalSymlinks(f.path)
	if err != nil {
		t.Fatal(err)
	}
	return "sqlite:///" + path
}

func (f *memberCreateTestFixture) scalar(t *testing.T, query string) int64 {
	t.Helper()
	stmt, _, err := f.conn.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() {
		t.Fatalf("no row for %s: %v", query, stmt.Err())
	}
	return stmt.ColumnInt64(0)
}

func (f *memberCreateTestFixture) checkRegistry(t *testing.T, members, runs, ordinal int64) {
	t.Helper()
	if got := f.scalar(t, "SELECT count(*) FROM members"); got != members {
		t.Fatalf("registry member count = %d; want %d", got, members)
	}
	if got := f.scalar(t, "SELECT count(*) FROM member_runs"); got != runs {
		t.Fatalf("registry run count = %d; want %d", got, runs)
	}
	if got := f.scalar(t, "SELECT last_window_ordinal FROM fleets WHERE fleet_id=1"); got != ordinal {
		t.Fatalf("fleet window ordinal = %d; want %d", got, ordinal)
	}
}

func (f *memberCreateTestFixture) unlockedWriter(t *testing.T, output io.Writer) io.Writer {
	t.Helper()
	return memberCreateTestWriter(func(p []byte) (int, error) {
		lock, err := panelock.TryAcquireLayout(f.url, f.fleet.FleetID)
		if err != nil || lock == nil {
			t.Fatalf("layout still owned during output %q: %v", p, err)
		}
		if err := lock.Close(); err != nil {
			t.Fatal(err)
		}
		return output.Write(p)
	})
}

type memberCreateTestWriter func([]byte) (int, error)

func (write memberCreateTestWriter) Write(p []byte) (int, error) { return write(p) }

func (f *memberCreateTestFixture) allowLaunch(t *testing.T, runner mux.CommandRunner, expectedAgent backend.Agent) *memberCreateTestLaunch {
	t.Helper()
	peer, err := storage.Invocation(f.path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { peer.Close() })
	launch := &memberCreateTestLaunch{t: t, conn: peer, url: f.canonicalURL(t), wantVersion: new("2.1.337")}
	executable := "/private/bin/" + string(expectedAgent)
	f.inputs = memberCreateHost{
		runner: runner,
		ensureNative: func(agent string, _ string) (string, error) {
			if agent != string(expectedAgent) {
				t.Fatalf("native availability checked %q; want %q", agent, expectedAgent)
			}
			return executable, nil
		},
		probeVersion: func(agent string, path string, deadline time.Time) (string, error) {
			remaining := time.Until(deadline)
			if agent != string(expectedAgent) || path != executable || remaining <= 0 || remaining > 2*time.Second {
				t.Fatalf("version probe agent=%q executable=%q remaining=%s", agent, path, remaining)
			}
			return "2.1.337", nil
		},
		cwd:          func() (string, error) { return f.home, nil },
		terminalSize: func() (artifact.TerminalSize, error) { return artifact.TerminalSize{Rows: 24, Cols: 80}, nil },
		creator: func() (host.ProcessIdentity, error) {
			return host.ProcessIdentity{PID: 301, StartIdentity: "creator"}, nil
		},
		nonce: func() (string, error) { return strings.Repeat("a", 64), nil },
		launchHost: func(server mux.CallerServer, target mux.PaneTarget, cwd string) lifecycle.LaunchHost {
			if server != (mux.CallerServer{Backend: "tmux", Name: memberCreateTestServer}) || cwd != f.home {
				t.Fatalf("launch host received server %+v, cwd %q", server, cwd)
			}
			launch.target = target
			return launch
		},
	}
	return launch
}

func memberCreateTestPrompt(run broker.RunRecord, selector, body string) string {
	ready := "cafleet message send --from-member-id " + strconv.FormatInt(run.MemberID, 10) +
		" --to-member-id " + strconv.FormatInt(run.DirectorMemberID, 10) + " \"ready\""
	if selector != "default" {
		ready += " --database-url '" + strings.ReplaceAll(selector, "'", "'\\''") + "'"
	}
	return "FLEET ID: " + strconv.FormatInt(run.FleetID, 10) +
		"\nDIRECTOR MEMBER ID: " + strconv.FormatInt(run.DirectorMemberID, 10) +
		"\nYOUR MEMBER ID: " + strconv.FormatInt(run.MemberID, 10) +
		"\nCODING AGENT: " + run.Backend + "\nDATABASE URL: " + selector + "\nREADY COMMAND: " + ready + "\n\n" + body
}

type memberCreateTestLaunch struct {
	t              *testing.T
	conn           *sqlite3.Conn
	url            string
	target         mux.PaneTarget
	actions        []string
	splitError     error
	wantVersion    *string
	descriptor     artifact.LaunchDescriptor
	descriptorPath string
	placement      broker.Placement
	run            broker.RunRecord
}

func (*memberCreateTestLaunch) Now() time.Time    { return time.Now() }
func (*memberCreateTestLaunch) WallStamp() string { return "2026-01-01T00:00:00Z" }
func (*memberCreateTestLaunch) CurrentExecutable() (string, error) {
	return "/private/bin/cafleet", nil
}

func (h *memberCreateTestLaunch) SplitRunner(name string, argv []string, deadline time.Time) (mux.SpawnedPane, error) {
	h.t.Helper()
	h.actions = append(h.actions, "split")
	want := []string{"/private/bin/cafleet", "--database-url", h.url, "__member-run", "--descriptor"}
	if len(argv) != 6 || !slices.Equal(argv[:5], want) || time.Until(deadline) <= 0 {
		h.t.Fatalf("runner argv = %q; want head %q and bounded launch", argv, want)
	}
	h.descriptorPath = argv[5]
	descriptor, err := artifact.LoadDescriptor(h.conn, argv[5])
	if err != nil {
		h.t.Fatal(err)
	}
	h.descriptor = descriptor
	h.run, err = broker.GetRun(h.conn, descriptor.Identity.RunID)
	if err != nil {
		h.t.Fatal(err)
	}
	member, err := broker.GetMember(h.conn, h.run.MemberID, h.run.FleetID)
	if err != nil || member == nil || member.Placement.MuxPaneID != nil ||
		name != strconv.FormatInt(h.run.MemberID, 10)+" - worker" ||
		!memberCreateTestEqualText(h.run.NativeVersion, h.wantVersion) {
		h.t.Fatalf("pending registration before split = %+v, %+v, %v; pane name %q", member, h.run, err, name)
	}
	h.placement = member.Placement
	if h.splitError != nil {
		return mux.SpawnedPane{}, h.splitError
	}
	return mux.SpawnedPane{PaneID: "%9", WindowID: "@9"}, nil
}

func memberCreateTestEqualText(a, b *string) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}

func (h *memberCreateTestLaunch) WaitPrepared(desc artifact.LaunchDescriptor, _ time.Time) (lifecycle.Prepared, error) {
	h.t.Helper()
	h.actions = append(h.actions, "prepare")
	memberCreateTestExec(h.t, h.conn, `UPDATE member_runs SET owner_kind='runner',owner_epoch=2,owner_pid=401,
		owner_start_identity='runner',runner_pid=401,runner_start_identity='runner' WHERE run_id=1`)
	id := desc.Identity
	id.OwnerEpoch = 2
	return lifecycle.Prepared{Identity: id, Runner: host.ProcessIdentity{PID: 401, StartIdentity: "runner"}}, nil
}

func (h *memberCreateTestLaunch) Start(prepared lifecycle.Prepared, placement broker.Placement, _ time.Time) (lifecycle.Started, error) {
	h.t.Helper()
	h.actions = append(h.actions, "start")
	if placement.MuxPaneID == nil || *placement.MuxPaneID != "%9" {
		h.t.Fatalf("start saw placement %+v", placement)
	}
	memberCreateTestExec(h.t, h.conn, `UPDATE member_runs SET status='running',child_pid=402,
		child_start_identity='child',started_at='2026-01-01T00:00:00Z' WHERE run_id=1`)
	return lifecycle.Started{
		Identity: prepared.Identity, Runner: prepared.Runner, Child: host.ProcessIdentity{PID: 402, StartIdentity: "child"},
	}, nil
}

func (h *memberCreateTestLaunch) ShutdownOwned(broker.RunRecord, lifecycle.ShutdownDeadlines) (lifecycle.ShutdownOutcome, error) {
	h.t.Fatal("unexpected owned runner shutdown")
	return lifecycle.ShutdownOutcome{}, errors.New("unexpected shutdown")
}

func (h *memberCreateTestLaunch) ClosePane(mux.SpawnedPane, time.Time) error {
	h.t.Fatal("unexpected close of a fixture pane")
	return errors.New("unexpected close")
}

func (h *memberCreateTestLaunch) RestoreLayoutAfterClose(mux.SpawnedPane, time.Time) error {
	h.t.Fatal("unexpected layout restoration")
	return errors.New("unexpected restoration")
}

type memberCreateTestLayoutRead struct {
	anchor, window, reply string
}

func memberCreateTestLayout(anchor, window, reply string) memberCreateTestLayoutRead {
	return memberCreateTestLayoutRead{anchor: anchor, window: window, reply: reply}
}

type memberCreateTestRunner struct {
	t     *testing.T
	reads []memberCreateTestLayoutRead
	pane  bool
}

func memberCreateTestMux(t *testing.T, reads ...memberCreateTestLayoutRead) *memberCreateTestRunner {
	t.Helper()
	runner := &memberCreateTestRunner{t: t, reads: reads, pane: true}
	t.Cleanup(func() {
		if len(runner.reads) > 0 {
			t.Errorf("layout for %s was never inspected", runner.reads[0].window)
		}
	})
	return runner
}

func (*memberCreateTestRunner) BinaryExists(name string) bool { return name == "tmux" }

func (r *memberCreateTestRunner) Run(argv []string) (string, error) {
	r.t.Fatalf("unbounded layout command %q", argv)
	return "", errors.New("unexpected unbounded layout command")
}

func (r *memberCreateTestRunner) RunFor(argv []string, remaining time.Duration) (string, error) {
	r.t.Helper()
	if len(r.reads) == 0 || remaining <= 0 || remaining > 10*time.Second {
		r.t.Fatalf("unexpected layout command %q with deadline %s", argv, remaining)
	}
	read := r.reads[0]
	var want []string
	var out string
	if r.pane {
		want = []string{"tmux", "-S", memberCreateTestServer, "display-message", "-p", "-t", read.anchor, "#{session_name}|#{window_id}|#{pane_id}"}
		out = "main|" + read.window + "|" + read.anchor + "\n"
	} else {
		want = []string{"tmux", "-S", memberCreateTestServer, "list-panes", "-t", read.window, "-F",
			"#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"}
		out = read.reply
		r.reads = r.reads[1:]
	}
	r.pane = !r.pane
	if !slices.Equal(argv, want) {
		r.t.Fatalf("layout command = %q; want %q", argv, want)
	}
	return out, nil
}

func memberCreateTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatal(err)
	}
}

func memberCreateTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("member create error = %v; want %q", err, want)
	}
}
