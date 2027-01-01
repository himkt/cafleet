package cli

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/director"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestFleetCreateCLIRejectsInvalidAgentBeforeDiscovery(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		t.Setenv("PATH", filepath.Join(fixture.root, "empty-path"))
		const diagnostic = "error: invalid value 'unavailable' for '--coding-agent <CODING_AGENT>' (possible values: claude, codex, opencode)\n\nFor more information, try '--help'.\n"
		fixture.check(t, processObservation{Status: 2, Stderr: diagnostic}, "fleet", "create", "--name", "fixture", "--coding-agent", "unavailable", "--json", "--database-url", fixture.url("missing"))
		if _, err := os.Stat(fixture.path("missing")); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("invalid command affected the missing database: %v", err)
		}
	})
}

func TestFleetCreateRefusesCompleteAncestryWithoutLaunchWrapper(t *testing.T) {
	fixture := brokerCLI{cliSandbox: newCLISandbox(t)}
	_, conn := fixture.database(t, "registry")
	const callerPID, shellPID = 30, 20
	inputs := fleetCreateHost{
		callerPID: callerPID,
		lookup: func(pid int) (*mux.CallerProcess, error) {
			switch pid {
			case callerPID:
				return &mux.CallerProcess{ParentPID: shellPID, Argv: []string{"cafleet", "fleet", "create"}}, nil
			case shellPID:
				return &mux.CallerProcess{ParentPID: 1, Argv: []string{"/bin/sh"}}, nil
			default:
				return nil, fmt.Errorf("unexpected ancestor PID %d", pid)
			}
		},
		isWrapper: func(int, []string) (bool, error) { return false, nil },
		nestedPIDNamespace: func() (bool, error) {
			return false, errors.New("checked pane namespace before establishing launch ancestry")
		},
		runner: &fleetCreateProbe{t: t},
	}
	_, err := createFleetWith(conn, "agents", "codex", inputs)
	const refusal = "cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it."
	if err == nil || err.Error() != refusal {
		t.Fatalf("create error=%v, want %q", err, refusal)
	}
	if got := brokerScalar(t, conn, `SELECT (SELECT count(*) FROM fleets) || ':' ||
		(SELECT count(*) FROM members) || ':' || (SELECT count(*) FROM member_placements) || ':' ||
		(SELECT count(*) FROM director_sessions)`); got != "0:0:0:0" {
		t.Fatalf("refused command changed registry rows: %q", got)
	}
}

func TestFleetCreateBindsLiveDirectorAndStoresInheritedLabel(t *testing.T) {
	for _, tc := range []struct{ backend, label string }{{"tmux", "main\r\nnext"}, {"herdr", ""}} {
		t.Run(tc.backend, func(t *testing.T) {
			f := newFleetCreateFixture(t, tc.backend)
			probe := f.probe(t, f.replies(tc.label)...)
			created, err := createFleetWith(f.writer, "agents", "codex", f.inputs(probe))
			if err != nil {
				t.Fatal(err)
			}
			binding, err := f.session.Binding(f.observer)
			if err != nil || binding == nil {
				t.Fatalf("read committed Director binding: %+v, %v", binding, err)
			}
			root := created.Director
			placement := binding.Placement
			if created.FleetID != binding.FleetID || root.MemberID != binding.DirectorID || root.FleetID != created.FleetID ||
				created.Name != "agents" || root.Kind != "director" || root.Name != "Director" || root.Runtime != nil ||
				root.RegisteredAt != created.CreatedAt || placement.CreatedAt != created.CreatedAt ||
				placement.Backend != tc.backend || placement.MuxServer != f.session.Server.Name || placement.CodingAgent != "codex" ||
				placement.MuxSession != f.session.Context.Session || placement.WindowOrdinal != 0 || placement.ColumnSide != "left" ||
				!fleetCreateMatches(placement.MuxWindowID, f.session.Context.WindowID) ||
				!fleetCreateMatches(placement.MuxPaneID, f.session.Context.PaneID) || !fleetCreateMatches(placement.MuxWindowName, tc.label) {
				t.Fatalf("created=%+v Director=%+v binding=%+v, inherited label %q", created, root, binding, tc.label)
			}
			second := f.probe(t)
			_, err = createFleetWith(f.writer, "duplicate", "codex", f.inputs(second))
			if err == nil || !strings.Contains(err.Error(), fmt.Sprintf("cafleet launch already bound to fleet %d director=%d", binding.FleetID, binding.DirectorID)) {
				t.Fatalf("duplicate registration error=%v", err)
			}
			if got := brokerScalar(t, f.observer, "SELECT count(*) FROM fleets"); got != "1" {
				t.Fatalf("duplicate registration left %s fleets", got)
			}
		})
	}
}

func TestFleetCreateRejectsPaneDriftAndRollsBackAfterBinding(t *testing.T) {
	for _, tc := range []struct{ name, detail string }{
		{"initial pane drift", "cafleet fleet create pane context does not match cafleet launch"},
		{"initial shell outside ancestry", "cafleet fleet create cannot verify cafleet launch pane"},
		{"pane drift during label read", `Director pane context changed during window label read: expected session="main" window_id="@1" pane_id="%5", found session="main" window_id="@2" pane_id="%5"`},
		{"fleet linkage rejected after binding", "fixture fleet linkage rejected"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newFleetCreateFixture(t, "tmux")
			steps := f.replies("inherited")
			switch tc.name {
			case "initial pane drift":
				steps[0].reply = "main|@2|%5\n"
				steps = steps[:1]
			case "initial shell outside ancestry":
				steps[1].reply = "%5|2147483647\n"
				steps = steps[:2]
			case "pane drift during label read":
				steps[3].reply = "main|@2|%5\n"
			case "fleet linkage rejected after binding":
				execBrokerSQL(t, f.writer, `CREATE TEMP TRIGGER veto_fleet_link BEFORE UPDATE OF director_member_id ON fleets
					WHEN EXISTS (SELECT 1 FROM director_sessions WHERE fleet_id=NEW.fleet_id)
					BEGIN SELECT RAISE(ABORT, 'fixture fleet linkage rejected'); END;`)
			}
			_, err := createFleetWith(f.writer, "agents", "codex", f.inputs(f.probe(t, steps...)))
			if err == nil || !strings.Contains(err.Error(), tc.detail) {
				t.Fatalf("create error=%v, want %q", err, tc.detail)
			}
			f.assertUnbound(t)
		})
	}
}

type fleetCreateFixture struct {
	writer, observer *sqlite3.Conn
	session          *director.Session
}

func newFleetCreateFixture(t *testing.T, backend string) fleetCreateFixture {
	t.Helper()
	sandbox := brokerCLI{cliSandbox: newCLISandbox(t)}
	_, writer := sandbox.database(t, "registry")
	observer, err := storage.Invocation(sandbox.path("registry"), time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := observer.Close(); err != nil {
			t.Error(err)
		}
	})
	execBrokerSQL(t, observer, "PRAGMA busy_timeout=0")

	child := exec.Command("/bin/cat")
	child.Dir, child.Env = sandbox.root, sandbox.environment()
	stdin, err := child.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := child.Start(); err != nil {
		stdin.Close()
		t.Fatal(err)
	}
	t.Cleanup(func() {
		stdin.Close()
		if err := child.Wait(); err != nil {
			t.Error(err)
		}
	})
	native, err := host.InspectProcess(child.Process.Pid)
	if err != nil || native == nil {
		t.Fatalf("inspect private native child: %v", err)
	}

	server := mux.CallerServer{Backend: backend, Name: filepath.Join(sandbox.root, "mux socket")}
	context := mux.PaneContext{Session: "main", WindowID: "@1", PaneID: "%5"}
	if backend == "herdr" {
		server.Name = "work"
		context = mux.PaneContext{Session: "w4", WindowID: "w4:t1", PaneID: "w4:p3N"}
	}
	session, err := director.Attach(writer, "codex", server, context, native.Identity)
	if err != nil {
		t.Fatalf("create private live session: %v", err)
	}
	return fleetCreateFixture{writer: writer, observer: observer, session: session}
}

func (f fleetCreateFixture) inputs(runner mux.CommandRunner) fleetCreateHost {
	const callerPID = 2_000_000
	nativePID, runnerPID := f.session.Native.PID, f.session.Runner.PID
	return fleetCreateHost{
		callerPID: callerPID,
		lookup: func(pid int) (*mux.CallerProcess, error) {
			switch pid {
			case callerPID:
				return &mux.CallerProcess{ParentPID: nativePID, Argv: []string{"cafleet", "fleet", "create"}}, nil
			case nativePID:
				return &mux.CallerProcess{ParentPID: runnerPID, Argv: []string{"codex", "app-server"}}, nil
			case runnerPID:
				return &mux.CallerProcess{ParentPID: 1, Argv: []string{"cafleet", "launch", "--", "codex"}}, nil
			default:
				return nil, fmt.Errorf("unexpected ancestor PID %d", pid)
			}
		},
		isWrapper: func(pid int, argv []string) (bool, error) {
			return pid == os.Getpid() && slices.Equal(argv, []string{"cafleet", "launch", "--", "codex"}), nil
		},
		nestedPIDNamespace: func() (bool, error) { return false, nil },
		runner:             runner,
	}
}

func (f fleetCreateFixture) assertUnbound(t *testing.T) {
	t.Helper()
	if !f.writer.GetAutocommit() {
		t.Fatal("registration left its transaction open")
	}
	execBrokerSQL(t, f.observer, "BEGIN IMMEDIATE; ROLLBACK")
	if got := brokerScalar(t, f.observer, `SELECT (SELECT count(*) FROM fleets) || ':' ||
		(SELECT count(*) FROM members) || ':' || (SELECT count(*) FROM member_placements) || ':' ||
		(SELECT count(*) FROM director_sessions WHERE fleet_id IS NULL)`); got != "0:0:0:1" {
		t.Fatalf("failed registration left durable rows or changed its session: %s", got)
	}
	if binding, err := f.session.Binding(f.observer); err != nil || binding != nil {
		t.Fatalf("failed registration left binding %+v, error %v", binding, err)
	}
}

type fleetCreateStep struct {
	argv  []string
	reply string
}

func (f fleetCreateFixture) replies(label string) []fleetCreateStep {
	server, pane := f.session.Server, f.session.Context
	if server.Backend == "herdr" {
		current := fleetCreateStep{
			argv:  []string{"herdr", "--session", server.Name, "pane", "current", "--pane", pane.PaneID},
			reply: fmt.Sprintf(`{"result":{"pane":{"workspace_id":%q,"tab_id":%q,"pane_id":%q}}}`, pane.Session, pane.WindowID, pane.PaneID),
		}
		return []fleetCreateStep{
			current,
			{argv: []string{"herdr", "--session", server.Name, "pane", "process-info", "--pane", pane.PaneID}, reply: fmt.Sprintf(`{"result":{"process_info":{"shell_pid":%d}}}`, f.session.Runner.PID)},
			{argv: []string{"herdr", "--session", server.Name, "tab", "get", pane.WindowID}, reply: fmt.Sprintf(`{"result":{"tab":{"tab_id":%q,"label":%q}}}`, pane.WindowID, label)},
			current,
		}
	}
	display := func(target, format, reply string) fleetCreateStep {
		return fleetCreateStep{argv: []string{"tmux", "-S", server.Name, "display-message", "-p", "-t", target, format}, reply: reply}
	}
	current := display(pane.PaneID, "#{session_name}|#{window_id}|#{pane_id}", fmt.Sprintf("%s|%s|%s\n", pane.Session, pane.WindowID, pane.PaneID))
	return []fleetCreateStep{
		current,
		display(pane.PaneID, "#{pane_id}|#{pane_pid}", fmt.Sprintf("%s|%d\n", pane.PaneID, f.session.Runner.PID)),
		display(pane.WindowID, "#{window_id}|#{window_name}", pane.WindowID+"|"+label+"\n"),
		current,
	}
}

type fleetCreateProbe struct {
	t        *testing.T
	backend  string
	observer *sqlite3.Conn
	steps    []fleetCreateStep
	index    int
	budget   time.Duration
}

func (f fleetCreateFixture) probe(t *testing.T, steps ...fleetCreateStep) *fleetCreateProbe {
	t.Helper()
	p := &fleetCreateProbe{t: t, backend: f.session.Server.Backend, observer: f.observer, steps: steps, budget: 5 * time.Second}
	t.Cleanup(func() {
		if p.index != len(p.steps) {
			t.Errorf("observed %d multiplexer reads, want %d", p.index, len(p.steps))
		}
	})
	return p
}

func (p *fleetCreateProbe) BinaryExists(name string) bool { return name == p.backend }

func (p *fleetCreateProbe) Run(argv []string) (string, error) { return p.RunFor(argv, 0) }

func (p *fleetCreateProbe) RunFor(argv []string, timeout time.Duration) (string, error) {
	p.t.Helper()
	if p.index >= len(p.steps) {
		p.t.Fatalf("unexpected multiplexer read %q", argv)
	}
	step := p.steps[p.index]
	if !slices.Equal(argv, step.argv) {
		p.t.Fatalf("multiplexer argv got %q, want %q", argv, step.argv)
	}
	locked := p.index >= 2
	tx, err := p.observer.BeginImmediate()
	if err == nil {
		if err := tx.Rollback(); err != nil {
			p.t.Fatal(err)
		}
	}
	if locked && (!errors.Is(err, sqlite3.BUSY) || timeout <= 0 || timeout > p.budget) {
		p.t.Fatalf("registration read outside its writer lock or deadline: lock probe %v, timeout %v, budget %v", err, timeout, p.budget)
	}
	if !locked && (err != nil || timeout != 0) {
		p.t.Fatalf("preflight read used writer lock or bounded runner: lock probe %v, timeout %v", err, timeout)
	}
	if locked {
		p.budget = timeout
	}
	p.index++
	return step.reply, nil
}

func fleetCreateMatches(value *string, want string) bool { return value != nil && *value == want }
