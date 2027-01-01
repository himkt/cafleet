//go:build darwin || linux

package director

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
)

func TestMain(m *testing.M) {
	if version := os.Getenv("CAFLEET_TEST_RESOLVER_VERSION"); version != "" && len(os.Args) == 2 && os.Args[1] == "--version" {
		fmt.Println(version)
		os.Exit(0)
	}
	os.Exit(m.Run())
}

func TestRelayAttachmentResolverAuthenticatesBeforeDatabaseSelection(t *testing.T) {
	for _, tc := range []struct {
		name, agent, version, want string
		args                       []string
		foreignExecutable          bool
	}{
		{name: "foreign executable", agent: "codex", version: "codex 0.177.4", want: "PTY child does not match the requested coding agent", foreignExecutable: true},
		{name: "OpenCode exact prefix", agent: "opencode", version: "opencode 2.4.5", args: []string{"mini", "--standalone=false"}, want: "opencode mini --standalone"},
		{name: "prerelease below Director floor", agent: "codex", version: "codex 0.177.3-rc.1", want: "Director delivery unavailable"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv("HOME", "relative-home")
			child, executable := resolverNativeFixture(t, tc.agent, tc.version)
			if tc.foreignExecutable {
				dir := t.TempDir()
				resolverWriteExecutable(t, filepath.Join(dir, tc.agent), "#!/bin/sh\nprintf 'codex 0.177.4\\n'\n")
				t.Setenv("PATH", dir)
			}
			resolve := NewRelayAttachmentResolverWithParser(nil, nil)
			ctx, cancel := resolverContext(t)
			defer cancel()
			got, err := resolve(ctx, child, append([]string{executable}, tc.args...), tc.agent, storage.Identity{})
			resolverRequireRefusal(t, got, err, tc.want)
		})
	}
}

func TestRelayAttachmentResolverSelectsRegistryLazilyAndVerifiesMux(t *testing.T) {
	child, executable := resolverNativeFixture(t, "codex", "codex 0.177.4+fixture.1")
	argv := []string{executable, "--literal=argument"}
	t.Setenv("HOME", "relative-home")
	defaultResolver := newRelayAttachmentResolver(nil, resolverCallerAncestry)
	defaultHome := t.TempDir()
	t.Setenv("HOME", defaultHome)
	defaultURL, err := config.DatabaseURL(nil)
	if err != nil {
		t.Fatal(err)
	}
	defaultPath, err := config.DatabasePath(defaultURL)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Dir(defaultPath), 0o700); err != nil {
		t.Fatal(err)
	}
	defaultReader := sessionTestOpen(t, defaultPath)
	if err := storage.Initialize(defaultReader); err != nil {
		t.Fatal(err)
	}
	defaultIdentity, err := storage.ReadIdentity(defaultReader)
	if err != nil {
		t.Fatal(err)
	}

	t.Run("default selected on request", func(t *testing.T) {
		resolverMuxFixture(t, os.Getpid(), "%19")
		ctx, cancel := resolverContext(t)
		defer cancel()
		got, err := defaultResolver(ctx, child, argv, "codex", defaultIdentity)
		resolverRequireAttachment(t, got, err, child, defaultIdentity)
		if sessions := sessionTestScalar(t, defaultReader, "SELECT count(*) FROM director_sessions"); sessions != "0" {
			t.Fatalf("resolver published %s Director sessions before relay admission", sessions)
		}
	})

	explicitPath := filepath.Join(t.TempDir(), "literal%20registry.db")
	explicitReader := sessionTestOpen(t, explicitPath)
	if err := storage.Initialize(explicitReader); err != nil {
		t.Fatal(err)
	}
	explicitIdentity, err := storage.ReadIdentity(explicitReader)
	if err != nil {
		t.Fatal(err)
	}
	explicitURL := "sqlite:///" + explicitPath
	for _, tc := range []struct {
		name, url, contextPane, want string
		identity                     storage.Identity
		panePID                      int
	}{
		{name: "literal explicit URL bypasses HOME", url: explicitURL, contextPane: "%19", identity: explicitIdentity, panePID: os.Getpid()},
		{name: "empty explicit URL", url: "", identity: explicitIdentity, want: "database URL must use the sqlite scheme"},
		{name: "request cannot select a different registry", url: explicitURL, identity: defaultIdentity, want: "database identity changed"},
		{name: "unrelated pane PID", url: explicitURL, identity: explicitIdentity, panePID: child.PID, want: "not an ancestor"},
		{name: "pane disappears after PID verification", url: explicitURL, identity: explicitIdentity, panePID: os.Getpid(), contextPane: "%20", want: "pane disappeared"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv("HOME", "relative-home")
			resolverMuxFixture(t, tc.panePID, tc.contextPane)
			ctx, cancel := resolverContext(t)
			defer cancel()
			resolve := newRelayAttachmentResolver(&tc.url, resolverCallerAncestry)
			got, err := resolve(ctx, child, argv, "codex", tc.identity)
			if tc.want != "" {
				resolverRequireRefusal(t, got, err, tc.want)
				return
			}
			resolverRequireAttachment(t, got, err, child, tc.identity)
		})
	}
}

func resolverCallerAncestry(context.Context) (mux.CallerAncestry, error) {
	callerPID := os.Getpid()
	walk := mux.WalkCaller(callerPID, func(pid int) (*mux.CallerProcess, error) {
		if pid != callerPID {
			return nil, fmt.Errorf("unexpected lookup for PID %d", pid)
		}
		return &mux.CallerProcess{ParentPID: 1, Argv: os.Args}, nil
	})
	return walk, walk.RequireComplete()
}

func resolverNativeFixture(t *testing.T, agent, version string) (host.ProcessIdentity, string) {
	t.Helper()
	dir := t.TempDir()
	path := filepath.Join(dir, agent)
	if err := os.Symlink(sessionTestExecutable(t), path); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir)
	t.Setenv("CAFLEET_TEST_RESOLVER_VERSION", version)
	return sessionTestChild(t).identity, path
}

func resolverMuxFixture(t *testing.T, panePID int, contextPane string) {
	t.Helper()
	for _, key := range []string{"HERDR_ENV", "HERDR_SESSION", "HERDR_SOCKET_PATH", "HERDR_PANE_ID"} {
		t.Setenv(key, "")
	}
	t.Setenv("TMUX", "/private/resolver,fixture.sock,111,0")
	t.Setenv("TMUX_PANE", "%19")
	script := fmt.Sprintf(`#!/bin/sh
[ "$#" -eq 7 ] && [ "$1" = '-S' ] && [ "$2" = '/private/resolver,fixture.sock' ] &&
[ "$3" = 'display-message' ] && [ "$4" = '-p' ] && [ "$5" = '-t' ] && [ "$6" = '%%19' ] || exit 21
case "$7" in
'#{pane_id}|#{pane_pid}') printf '%%s\n' '%%19|%d';;
'#{session_name}|#{window_id}|#{pane_id}') printf '%%s\n' 'resolver-session|@6|%s';;
*) exit 22;;
esac
`, panePID, contextPane)
	resolverWriteExecutable(t, filepath.Join(os.Getenv("PATH"), "tmux"), script)
}

func resolverWriteExecutable(t *testing.T, path, script string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
}

func resolverContext(t *testing.T) (context.Context, context.CancelFunc) {
	t.Helper()
	return context.WithTimeout(t.Context(), 5*time.Second)
}

func resolverRequireAttachment(t *testing.T, got *RelayAttachment, err error, child host.ProcessIdentity, database storage.Identity) {
	t.Helper()
	if err != nil || got == nil || got.Conn == nil || got.Close == nil {
		t.Fatalf("resolve attachment = %+v, %v", got, err)
	}
	defer func() {
		if err := got.Close(); err != nil {
			t.Errorf("close transferred attachment connection: %v", err)
		}
	}()
	wantServer := mux.CallerServer{Backend: "tmux", Name: "/private/resolver,fixture.sock"}
	wantPane := mux.PaneContext{Session: "resolver-session", WindowID: "@6", PaneID: "%19"}
	if got.Agent != "codex" || got.Version != "0.177.4+fixture.1" || got.Native != child || got.Server != wantServer || got.Context != wantPane || !got.Database.Same(database) {
		t.Fatalf("resolved attachment = %+v", got)
	}
	if live, err := storage.ReadIdentity(got.Conn); err != nil || !live.Same(database) {
		t.Fatalf("transferred connection identity = %+v, %v", live, err)
	}
}

func resolverRequireRefusal(t *testing.T, got *RelayAttachment, err error, want string) {
	t.Helper()
	if got != nil && got.Close != nil {
		t.Cleanup(func() {
			if err := got.Close(); err != nil {
				t.Error(err)
			}
		})
	}
	if got != nil || err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("resolve attachment = %+v, %v; want refusal containing %q", got, err, want)
	}
}
