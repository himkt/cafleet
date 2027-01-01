package cli

import (
	"bytes"
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"syscall"
	"testing"
)

const cliLaunchTestUsage = "cafleet launch [--database-url URL] -- COMMAND [ARG...]"

func TestDirectorLaunchCLIParseAndHelpDoNotEnterPreflight(t *testing.T) {
	const help = "\n\nFor more information, try '--help'.\n"
	const usage = "\n\nUsage: " + cliLaunchTestUsage
	const missing = "error: the following required arguments were not provided: <COMMAND>..." + usage + help
	const duplicate = "error: the argument '--database-url <URL>' cannot be used multiple times"
	const launchHelp = "Run a command in an interactive PTY inside tmux or herdr\n\nUsage: " + cliLaunchTestUsage + `

Arguments:
  <COMMAND>...  Command followed by the arguments to forward literally

Options:
      --database-url <URL>  ` + databaseHelp + `
  -h, --help                Print help

Example
  cafleet launch -- codex resume
  cafleet launch -- codex --no-daemon --model MODEL

Director delivery waits for verified empty chat. Editing a staged notification cancels automatic Enter.
`
	for _, tc := range []struct {
		name string
		args []string
		want processObservation
	}{
		{"help", []string{"launch", "--help"}, processObservation{Stdout: launchHelp}},
		{"missing separator and command", []string{"launch"}, processObservation{Status: 2, Stderr: missing}},
		{"bare command needs separator", []string{"launch", "native"}, processObservation{Status: 2, Stderr: "error: unexpected argument 'native' found" + usage + help}},
		{"separator without a command", []string{"launch", "--"}, processObservation{Status: 2, Stderr: missing}},
		{"empty executable token", []string{"launch", "--", ""}, processObservation{Status: 2, Stderr: "Error: cafleet launch requires a command after --\n"}},
		{"unknown launch flag", []string{"launch", "--bad", "--", "native"}, processObservation{Status: 2, Stderr: "error: unexpected argument '--bad' found\n\n  tip: to pass '--bad' as a value, use '-- --bad'" + usage + help}},
		{"repeated root URL", []string{"--database-url=a", "--database-url=b", "launch", "--", "native"}, processObservation{Status: 2, Stderr: duplicate + "\n\nUsage: cafleet [OPTIONS] <COMMAND>" + help}},
		{"repeated leaf URL", []string{"launch", "--database-url=a", "--database-url=b", "--", "native"}, processObservation{Status: 2, Stderr: duplicate + usage + help}},
		{"missing URL before delimiter", []string{"launch", "--database-url", "--", "native"}, processObservation{Status: 2, Stderr: "error: invalid value '' for '--database-url <URL>'" + help}},
		{"invalid native UTF-8", []string{"launch", "--", "native", "bad\xff"}, processObservation{Status: 2, Stderr: "error: invalid UTF-8 was detected in one or more arguments" + usage + help}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newCLILaunchFixture(t)
			if got := fixture.run(tc.args); got != tc.want || len(fixture.calls) != 0 {
				t.Fatalf("launch %q = %s, calls %q; want %s without preflight", tc.args, got, fixture.calls, tc.want)
			}
		})
	}
}

func TestDirectorLaunchCLIForwardsOnlyResolvedArgvZeroAndRawDatabaseSelection(t *testing.T) {
	for _, tc := range []struct {
		name, command, executable, path string
		rootURL, leafURL, wantURL       *string
		status                          int
	}{
		{name: "omitted URL and empty PATH", command: "native", executable: "/native", status: 143},
		{name: "relative PATH and deepest raw URL", command: "native", executable: "/tools/native", path: "tools", rootURL: new("sqlite:////outside/root"), leafURL: new("not a database URL"), wantURL: new("not a database URL"), status: 23},
		{name: "explicit path with an empty leaf override", command: "./tools/native", executable: "/./tools/native", path: "/absent", rootURL: new("root"), leafURL: new(""), wantURL: new(""), status: 0},
		{name: "raw root URL only", command: "native", executable: "/tools/native", path: "tools", rootURL: new("sqlite:////not opened/work.db"), wantURL: new("sqlite:////not opened/work.db"), status: 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newCLILaunchFixture(t)
			fixture.loopStatus = tc.status
			t.Setenv("PATH", tc.path)
			executable := fixture.cwd + tc.executable
			cliLaunchTestFile(t, executable)
			var args []string
			if tc.rootURL != nil {
				args = append(args, "--database-url", *tc.rootURL)
			}
			args = append(args, "launch")
			if tc.leafURL != nil {
				args = append(args, "--database-url="+*tc.leafURL)
			}
			tail := []string{"", "--", "--database-url", "native value", "line\nbreak", `$x; * | & "quoted"`, "日本語"}
			args = append(args, "--", tc.command)
			args = append(args, tail...)
			original := slices.Clone(args)
			if got := fixture.run(args); got != (processObservation{Status: tc.status}) {
				t.Fatalf("native status = %s; want status %d with no CLI output", got, tc.status)
			}
			if !slices.Equal(fixture.calls, []string{"stdin", "stdout", "mux", "cwd", "loop"}) || !slices.Equal(args, original) {
				t.Fatalf("launch calls %q or caller argv %q changed", fixture.calls, args)
			}
			got := fixture.request
			wantArgv := append([]string{executable}, tail...)
			if !slices.Equal(got.argv, wantArgv) || got.cwd != fixture.cwd || !cliLaunchTestSameURL(got.databaseURL, tc.wantURL) {
				t.Fatalf("loop received argv %q, cwd %q, raw URL %v; want %q, %q, %v", got.argv, got.cwd, got.databaseURL, wantArgv, fixture.cwd, tc.wantURL)
			}
			if got.stdin != fixture.stdin || got.stdout != &fixture.stdout || got.stderr != &fixture.stderr {
				t.Fatal("loop did not receive the CLI's original streams")
			}
		})
	}
}

func TestDirectorLaunchCLIOrdersPreflightBeforeResolutionAndLoop(t *testing.T) {
	const terminal = "Error: cafleet launch requires interactive stdin and stdout\n"
	for _, tc := range []struct {
		name, want string
		configure  func(*cliLaunchFixture)
		calls      []string
	}{
		{"stdin is not a terminal", terminal, func(f *cliLaunchFixture) { f.terminalInput = false }, []string{"stdin"}},
		{"stdout is not a terminal", terminal, func(f *cliLaunchFixture) { f.terminalOutput = false }, []string{"stdin", "stdout"}},
		{"mux refusal precedes lookup", "Error: injected mux refusal\n", func(f *cliLaunchFixture) { f.muxErr = errors.New("injected mux refusal") }, []string{"stdin", "stdout", "mux"}},
		{"cwd failure precedes lookup", "Error: member runtime: injected cwd failure\n", func(f *cliLaunchFixture) { f.cwdErr = errors.New("injected cwd failure") }, []string{"stdin", "stdout", "mux", "cwd"}},
		{"missing executable", "Error: executable \"native\" not found on PATH\n", func(*cliLaunchFixture) {}, []string{"stdin", "stdout", "mux", "cwd"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newCLILaunchFixture(t)
			tc.configure(fixture)
			got := fixture.run([]string{"launch", "--database-url=bad url", "--", "native"})
			if got != (processObservation{Status: 1, Stderr: tc.want}) || !slices.Equal(fixture.calls, tc.calls) {
				t.Fatalf("launch = %s, calls %q; want status 1, stderr %q, calls %q", got, fixture.calls, tc.want, tc.calls)
			}
		})
	}
}

func TestDirectorLaunchCLIReportsLoopApplicationError(t *testing.T) {
	fixture := newCLILaunchFixture(t)
	cliLaunchTestFile(t, filepath.Join(fixture.cwd, "native"))
	fixture.loopErr = errors.New("injected Director loop failure")
	if got := fixture.run([]string{"launch", "--", "native"}); got != (processObservation{Status: 1, Stderr: "Error: injected Director loop failure\n"}) || !slices.Contains(fixture.calls, "loop") {
		t.Fatalf("loop failure = %s, calls %q", got, fixture.calls)
	}
}

func TestDirectorLaunchCLIRejectsNonUTF8PathResolvedFromPATH(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("fixture requires filesystem support for invalid UTF-8 names")
	}
	fixture := newCLILaunchFixture(t)
	const invalid = "tools\xff"
	dir := filepath.Join(fixture.cwd, invalid)
	if err := os.Mkdir(dir, 0o700); err != nil {
		if errors.Is(err, syscall.EILSEQ) {
			t.Skipf("fixture filesystem rejects invalid UTF-8 names: %v", err)
		}
		t.Fatal(err)
	}
	t.Setenv("PATH", invalid)
	cliLaunchTestFile(t, filepath.Join(dir, "native"))
	if got := fixture.run([]string{"launch", "--", "native"}); got != (processObservation{Status: 1, Stderr: "Error: native executable path is not UTF-8\n"}) || slices.Contains(fixture.calls, "loop") {
		t.Fatalf("launch with invalid resolved path = %s, calls %q", got, fixture.calls)
	}
}

type cliLaunchFixture struct {
	stdin                         *strings.Reader
	stdout, stderr                bytes.Buffer
	cwd                           string
	terminalInput, terminalOutput bool
	muxErr, cwdErr, loopErr       error
	loopStatus                    int
	calls                         []string
	request                       directorLaunchRequest
}

func newCLILaunchFixture(t *testing.T) *cliLaunchFixture {
	t.Helper()
	t.Setenv("PATH", "")
	t.Setenv("HOME", "invalid relative home")
	return &cliLaunchFixture{stdin: strings.NewReader("private input"), cwd: t.TempDir(), terminalInput: true, terminalOutput: true}
}

func (f *cliLaunchFixture) run(args []string) processObservation {
	launch := directorLaunchInputs{
		isTerminal: func(stream any) bool {
			switch stream {
			case f.stdin:
				f.calls = append(f.calls, "stdin")
				return f.terminalInput
			case &f.stdout:
				f.calls = append(f.calls, "stdout")
				return f.terminalOutput
			default:
				f.calls = append(f.calls, "unexpected terminal check")
				return false
			}
		},
		detectMultiplexer: func() error {
			f.calls = append(f.calls, "mux")
			return f.muxErr
		},
		workingDirectory: func() (string, error) {
			f.calls = append(f.calls, "cwd")
			return f.cwd, f.cwdErr
		},
		runLoop: func(request directorLaunchRequest) (int, error) {
			f.calls = append(f.calls, "loop")
			f.request = request
			return f.loopStatus, f.loopErr
		},
	}
	status := runCommand(args, commandContext{stdin: f.stdin, stdout: &f.stdout, stderr: &f.stderr, directorLaunch: launch})
	return processObservation{Status: status, Stdout: f.stdout.String(), Stderr: f.stderr.String()}
}

func cliLaunchTestFile(t *testing.T, path string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("private resolution fixture\n"), 0o700); err != nil {
		t.Fatal(err)
	}
}

func cliLaunchTestSameURL(a, b *string) bool {
	return (a == nil && b == nil) || (a != nil && b != nil && *a == *b)
}
