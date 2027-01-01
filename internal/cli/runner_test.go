package cli

import (
	"bytes"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const runnerCLIUsage = "Usage: cafleet __member-run [OPTIONS] --descriptor <ABSOLUTE_PATH>"
const runnerCLIHelpHint = "\n\nFor more information, try '--help'.\n"

func TestRunnerCLIValidatesDescriptorArgumentsBeforeOpeningDatabase(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		for _, tc := range []struct {
			name string
			args []string
			want string
		}{
			{"required flag", nil, "error: the following required arguments were not provided: --descriptor <ABSOLUTE_PATH>\n\nUsage: cafleet __member-run --descriptor <ABSOLUTE_PATH>" + runnerCLIHelpHint},
			{"required value", []string{"--descriptor"}, "error: invalid value '' for '--descriptor <ABSOLUTE_PATH>'" + runnerCLIHelpHint},
			{"repeated descriptor", []string{"--descriptor", "/fixture/a", "--descriptor", "/fixture/b"},
				"error: the argument '--descriptor <ABSOLUTE_PATH>' cannot be used multiple times\n\n" + runnerCLIUsage + runnerCLIHelpHint},
			{"trailing positional", []string{"--descriptor", "/fixture/a", "extra"},
				"error: unexpected argument 'extra' found\n\n" + runnerCLIUsage + runnerCLIHelpHint},
		} {
			t.Run(tc.name, func(t *testing.T) {
				args := append([]string{"--database-url", fixture.url("missing"), "__member-run"}, tc.args...)
				fixture.check(t, processObservation{Status: 2, Stderr: tc.want}, args...)
			})
		}
		if _, err := os.Lstat(fixture.path("missing")); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("invalid argv created or touched the missing database: %v", err)
		}
		help := fixture.run(t, "--help")
		if help.Status != 0 || help.Stderr != "" || strings.Contains(help.Stdout, "__member-run") {
			t.Fatalf("root help exposed the hidden runner: %v", help)
		}
		const runnerHelp = runnerCLIUsage + "\n\nOptions:\n" +
			"      --database-url <URL>          SQLite database URL `sqlite:///<path>` [default: the running version's database under ~/.local/share/cafleet]\n" +
			"      --descriptor <ABSOLUTE_PATH>  \n" +
			"  -h, --help                        Print help\n"
		fixture.check(t, processObservation{Stdout: runnerHelp}, "__member-run", "--help")
	})
}

type runnerCLIFixture struct {
	brokerCLI
	databaseURL, descriptorPath string
	descriptor                  artifact.LaunchDescriptor
}

func newRunnerCLIFixture(t *testing.T) runnerCLIFixture {
	t.Helper()
	// The actual artifact registry checks the complete Unix socket path on macOS.
	scratch, err := os.MkdirTemp("/tmp", "cr-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(scratch); err != nil {
			t.Error(err)
		}
	})
	root, err := filepath.EvalSymlinks(scratch)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(root, "databases"), 0o700); err != nil {
		t.Fatal(err)
	}
	fixture := brokerCLI{cliSandbox: cliSandbox{root: root}}
	url, conn := fixture.database(t, "runner")
	seedBrokerFleet(t, conn)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	pending, err := lifecycle.RegisterPendingRun(conn, lifecycle.PendingMemberSpec{
		FleetID: 1, Name: "runner fixture", WindowName: "cafleet-1-1",
		Placement: broker.Placement{Backend: "tmux", MuxSession: "fixture", MuxServer: filepath.Join(root, "mux"),
			WindowOrdinal: 1, ColumnSide: "left", CodingAgent: "codex"},
	}, lifecycle.RunSettings{
		DatabaseIdentity: identity, Creator: host.ProcessIdentity{PID: os.Getpid(), StartIdentity: "creator-generation"},
		LaunchNonce: strings.Repeat("a", 64), ResolvedMode: "approve-for-me",
	}, deadline)
	if err != nil {
		t.Fatal(err)
	}
	allocation, err := artifact.CreateRunArtifacts(conn, pending.Run.RunID, deadline)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := allocation.Close(); err != nil {
			t.Error(err)
		}
	})
	run, err := broker.GetRun(conn, pending.Run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	descriptor, err := artifact.NewLaunchDescriptor(run, artifact.SpawnSpec{
		Argv: []string{filepath.Join(root, "fixture-native"), "argument with spaces", "literal 世界"},
		Cwd:  root, Environment: [][2]string{{"FIXTURE", "value with spaces"}},
		Size: artifact.TerminalSize{Rows: 23, Cols: 81},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := allocation.WriteDescriptor(descriptor); err != nil {
		t.Fatal(err)
	}
	return runnerCLIFixture{brokerCLI: fixture, databaseURL: url, descriptorPath: allocation.Paths.Descriptor, descriptor: descriptor}
}

func TestRunnerCLIRefusesUntrustedDescriptorsBeforeSideEffects(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, _ brokerCLI) {
		f := newRunnerCLIFixture(t)
		initial, err := os.ReadFile(f.descriptorPath)
		if err != nil {
			t.Fatal(err)
		}
		copied := filepath.Join(f.root, "copied.json")
		malformed := filepath.Join(f.root, "unallocated.json")
		writeSetupFile(t, copied, string(initial), 0o600)
		writeSetupFile(t, malformed, `{"schema_version":1}`, 0o600)
		scratch := setupFixture{sandbox: f.cliSandbox}
		for _, tc := range []struct{ name, path, want string }{
			{"relative descriptor", "copied.json", "absolute runner descriptor path required"},
			{"malformed descriptor", malformed, "malformed launch descriptor"},
			{"valid metadata at unallocated path", copied, "runner descriptor was not allocated for this run"},
			{"mismatched owner epoch at allocated path", f.descriptorPath, "launch descriptor identity mismatch"},
		} {
			t.Run(tc.name, func(t *testing.T) {
				if tc.path == f.descriptorPath {
					changed := strings.Replace(string(initial), `"owner_epoch":1`, `"owner_epoch":2`, 1)
					if changed == string(initial) {
						t.Fatal("test descriptor has no creator epoch")
					}
					writeSetupFile(t, f.descriptorPath, changed, 0o600)
				}
				before := setupTree(t, scratch, false)
				f.check(t, processObservation{Status: 1, Stderr: "Error: " + tc.want + "\n"},
					"__member-run", "--database-url", f.databaseURL, "--descriptor", tc.path)
				assertSetupTree(t, setupTree(t, scratch, false), before)
			})
		}
	})
}

func TestRunnerCLIHandsValidatedDescriptorToInjectedServiceOnce(t *testing.T) {
	f := newRunnerCLIFixture(t)
	scratch := setupFixture{sandbox: f.cliSandbox}
	before := setupTree(t, scratch, false)
	calls := 0
	spec := memberRunnerCommandWith(func(conn *sqlite3.Conn, path string, descriptor artifact.LaunchDescriptor) (int, error) {
		calls++
		if path != f.descriptorPath || !descriptor.Identity.Same(f.descriptor.Identity) || !reflect.DeepEqual(descriptor.Spawn, f.descriptor.Spawn) {
			t.Fatal("runner service received different validated launch inputs")
		}
		if conn.Filename("main").Database() != f.path("runner") {
			t.Fatal("runner service received a different database")
		}
		run, err := broker.GetRun(conn, descriptor.Identity.RunID)
		if err != nil || run.OwnerKind != "creator" || run.OwnerEpoch != descriptor.Identity.OwnerEpoch {
			t.Fatalf("runner ownership changed before service handoff: %v", err)
		}
		return 7, nil
	})
	var output bytes.Buffer
	root := commandSpec{children: map[string]commandSpec{"__member-run": spec}}
	invoke := func(path string) error {
		return routeCommand(root, commandContext{stdout: &output}, []string{
			"--database-url", f.url("missing"), "__member-run", "--descriptor=" + path, "--database-url=" + f.databaseURL,
		}, "", func(_ string, ctx commandContext, args []string) error {
			return ctx.spec.run(ctx, args)
		})
	}
	if err := invoke("relative.json"); err == nil || err.Error() != "absolute runner descriptor path required" || calls != 0 {
		t.Fatalf("invalid descriptor reached the injected service: calls=%d, error=%v", calls, err)
	}
	if err := invoke(f.descriptorPath); err != nil {
		var exit commandResult
		if !errors.As(err, &exit) || exit.status != 7 || exit.text != "" {
			t.Fatalf("runner did not preserve the service exit status: %#v", err)
		}
	} else {
		t.Fatal("runner dropped the nonzero service exit status")
	}
	if calls != 1 || output.Len() != 0 {
		t.Fatalf("runner service calls=%d, stdout=%q; want one call and no extra stdout", calls, output.String())
	}
	assertSetupTree(t, setupTree(t, scratch, false), before)
}

func memberRunnerCommandWith(service func(*sqlite3.Conn, string, artifact.LaunchDescriptor) (int, error)) commandSpec {
	spec := memberRunnerCommand()
	spec.run = func(ctx commandContext, args []string) error {
		return runMemberRunner(ctx, args, service)
	}
	return spec
}
