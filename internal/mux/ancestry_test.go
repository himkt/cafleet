package mux

import (
	"errors"
	"slices"
	"testing"
)

const ancestryTestSandboxHint = ". If sandboxed, retry the standalone command with host approval in the same Director session."

func TestCallerAncestryRequiresACompleteWalk(t *testing.T) {
	const prefix = "cannot identify Director launch: "
	for _, tc := range []struct {
		name   string
		parent *CallerProcess
		err    error
		want   string
	}{
		{name: "reaches init", parent: &CallerProcess{ParentPID: 1}},
		{name: "missing ancestor", want: prefix + "ancestry stopped at pid 20"},
		{name: "parent zero", parent: &CallerProcess{}, want: prefix + "ancestry stopped at pid 20"},
		{name: "probe failed", err: errors.New("ancestry probe failed"), want: prefix + "ancestry probe failed"},
		{name: "sandbox operation refusal", err: errors.New("reading pid 20: Operation not permitted"), want: prefix + "reading pid 20: Operation not permitted" + ancestryTestSandboxHint},
		{name: "sandbox permission refusal", err: errors.New("reading pid 20: Permission denied"), want: prefix + "reading pid 20: Permission denied" + ancestryTestSandboxHint},
	} {
		t.Run(tc.name, func(t *testing.T) {
			walk := WalkCaller(30, func(pid int) (*CallerProcess, error) {
				switch pid {
				case 30:
					return &CallerProcess{ParentPID: 20}, nil
				case 20:
					return tc.parent, tc.err
				default:
					t.Fatalf("unexpected ancestry lookup for pid %d", pid)
					return nil, nil
				}
			})
			ancestryTestError(t, walk.RequireComplete(), tc.want)
		})
	}
}

func TestCallerAncestryReportsTheLastRecordedPIDAtWalkLimit(t *testing.T) {
	const first = 100_000
	const limit = 4096
	calls := 0
	walk := WalkCaller(first, func(pid int) (*CallerProcess, error) {
		calls++
		return &CallerProcess{ParentPID: pid - 1}, nil
	})
	if calls != limit {
		t.Fatalf("ancestry lookups = %d; want %d", calls, limit)
	}
	ancestryTestError(t, walk.RequireComplete(), "cannot identify Director launch: ancestry stopped at pid 95905")
}

func TestCallerAncestryRejectsEnclosingLaunchesAndWrapperProbeErrors(t *testing.T) {
	for _, tc := range []struct {
		name       string
		matches    []int
		probeError int
		want       string
	}{
		{name: "ordinary launch skips its own argv", matches: []int{30}},
		{name: "enclosing relay-only launch", matches: []int{20}, want: "nested cafleet launch sessions are unsupported"},
		{name: "multiple wrappers", matches: []int{20, 10}, want: "multiple cafleet launch ancestors"},
		{name: "wrapper observation failed", matches: []int{20}, probeError: 10, want: "executable observation failed"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			walk := ancestryTestWalk(map[int]CallerProcess{
				30: {ParentPID: 20, Argv: []string{"cafleet", "launch", "--", "tool"}},
				20: {ParentPID: 10, Argv: []string{"cafleet", "launch", "--", "bash"}},
				10: {ParentPID: 1, Argv: []string{"cafleet", "launch", "--", "codex"}},
			})
			var inspected []int
			err := walk.ValidateLaunch(func(pid int, _ []string) (bool, error) {
				inspected = append(inspected, pid)
				if pid == tc.probeError {
					return false, errors.New("executable observation failed")
				}
				return slices.Contains(tc.matches, pid), nil
			})
			ancestryTestError(t, err, tc.want)
			if want := []int{20, 10}; !slices.Equal(inspected, want) {
				t.Fatalf("wrapper observations = %v; want %v", inspected, want)
			}
		})
	}
}

func TestCallerAncestryChecksCompletenessBeforeClassifyingWrappers(t *testing.T) {
	walk := ancestryTestWalk(map[int]CallerProcess{
		30: {ParentPID: 20, Argv: []string{"cafleet", "fleet", "create"}},
		20: {ParentPID: 10, Argv: []string{"cafleet", "launch", "--", "codex"}},
	})
	unexpected := func(pid int, _ []string) (bool, error) {
		t.Fatalf("incomplete ancestry classified pid %d", pid)
		return false, nil
	}
	const want = "cannot identify Director launch: ancestry stopped at pid 10"
	ancestryTestError(t, walk.ValidateLaunch(unexpected), want)
	_, _, err := walk.RequireLaunchWrapper(unexpected)
	ancestryTestError(t, err, want)
}

func TestCallerAncestryRequiresAUniqueRegistrationWrapper(t *testing.T) {
	walk := ancestryTestWalk(map[int]CallerProcess{
		30: {ParentPID: 20, Argv: []string{"cafleet", "fleet", "create"}},
		20: {ParentPID: 10, Argv: []string{"codex"}},
		10: {ParentPID: 1, Argv: []string{"cafleet", "launch", "--", "codex"}},
	})
	const missing = "cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it."
	_, _, err := walk.RequireLaunchWrapper(func(pid int, _ []string) (bool, error) { return pid == 30, nil })
	ancestryTestError(t, err, missing)
	_, _, err = walk.RequireLaunchWrapper(func(pid int, _ []string) (bool, error) { return pid != 30, nil })
	ancestryTestError(t, err, "multiple cafleet launch ancestors")
	index, pid, err := walk.RequireLaunchWrapper(func(pid int, _ []string) (bool, error) { return pid == 10, nil })
	if index != 2 || pid != 10 || err != nil {
		t.Fatalf("wrapper = index %d pid %d, %v; want index 2 pid 10", index, pid, err)
	}
	ancestryTestError(t, walk.RequireNativeChild(index, 20), "")
	ancestryTestError(t, walk.RequireNativeChild(index, 30), "caller is not descended from the native Director")
}

func TestCallerAncestryOuterSliceRetainsWrapperAndExcludesInnerServer(t *testing.T) {
	for _, tc := range []struct {
		name       string
		wrapper    []string
		outer      []string
		wantShared int
	}{
		{"inner server excluded", []string{"cafleet", "launch", "--", "codex"}, []string{"sh"}, 0},
		{"outer server retained", []string{"cafleet", "launch", "--", "codex"}, []string{"codex", "app-server"}, 5},
		{"wrapper retained as first entry", []string{"cafleet", "launch", "--", "codex", "app-server"}, []string{"codex", "app-server"}, 10},
	} {
		t.Run(tc.name, func(t *testing.T) {
			walk := ancestryTestWalk(map[int]CallerProcess{
				30: {ParentPID: 25, Argv: []string{"cafleet", "fleet", "create"}},
				25: {ParentPID: 20, Argv: []string{"codex", "app-server"}},
				20: {ParentPID: 10, Argv: []string{"codex"}},
				10: {ParentPID: 5, Argv: tc.wrapper},
				5:  {ParentPID: 1, Argv: tc.outer},
			})
			index, _, err := walk.RequireLaunchWrapper(func(pid int, _ []string) (bool, error) { return pid == 10, nil })
			ancestryTestError(t, err, "")
			outer := walk.OuterFrom(index)
			ancestryTestError(t, outer.RequireComplete(), "")
			got := outer.SharedServer()
			if tc.wantShared == 0 {
				if got != nil {
					t.Fatalf("outer ancestry reported inner server: %+v", got)
				}
			} else if got == nil || got.PID != tc.wantShared || got.Label != "codex app-server" {
				t.Fatalf("outer shared server = %+v; want codex app-server at pid %d", got, tc.wantShared)
			}
		})
	}
}

func TestLaunchWrapperCandidateRequiresExecutableIdentityAndOriginalTokens(t *testing.T) {
	const mismatch = "ancestor cafleet launch uses another executable; select the launching binary"
	const parseFailure = "cannot identify ancestor CAFleet command"
	for _, tc := range []struct {
		name, executable, argv0, wantErr string
		same, parse, launch, want        bool
		parseErr                         error
	}{
		{name: "same executable under another name", executable: "/opt/renamed", argv0: "renamed", same: true, parse: true, launch: true, want: true},
		{name: "foreign executable named cafleet", executable: "/opt/cafleet", argv0: "renamed", parse: true, launch: true, wantErr: mismatch},
		{name: "foreign executable invokes CAFleet argv", executable: "/opt/other", argv0: "/custom/bin/cafleet", parse: true, launch: true, wantErr: mismatch},
		{name: "cafleet in a later argument is irrelevant", executable: "/opt/other", argv0: "other"},
		{name: "other subcommand from foreign cafleet", executable: "/opt/cafleet", argv0: "cafleet", parse: true},
		{name: "malformed CAFleet command", executable: "/opt/cafleet", argv0: "cafleet", same: true, parse: true, parseErr: errors.New(parseFailure), wantErr: parseFailure},
	} {
		t.Run(tc.name, func(t *testing.T) {
			argv := []string{tc.argv0, "launch", "--database-url", "sqlite:////tmp/selected database", "--", "codex", "cafleet", ""}
			if tc.parseErr != nil {
				argv = []string{tc.argv0, "--malformed"}
			} else if tc.parse && !tc.launch {
				argv = []string{tc.argv0, "doctor"}
			}
			original := slices.Clone(argv)
			parses := 0
			got, err := LaunchWrapperCandidate(tc.same, tc.executable, argv, func(tokens []string) (bool, error) {
				parses++
				if !slices.Equal(tokens, original) {
					t.Fatalf("CLI parser received %q; want original argv %q", tokens, original)
				}
				return tc.launch, tc.parseErr
			})
			ancestryTestError(t, err, tc.wantErr)
			if got != tc.want || parses > 1 || (parses == 1) != tc.parse {
				t.Fatalf("wrapper = %t, parser calls = %d; want wrapper %t, parse = %t", got, parses, tc.want, tc.parse)
			}
		})
	}
}

func ancestryTestWalk(entries map[int]CallerProcess) CallerAncestry {
	return WalkCaller(30, func(pid int) (*CallerProcess, error) {
		entry, ok := entries[pid]
		if !ok {
			return nil, nil
		}
		return &entry, nil
	})
}

func ancestryTestError(t *testing.T, err error, want string) {
	t.Helper()
	if want == "" {
		if err != nil {
			t.Fatal(err)
		}
		return
	}
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v; want %q", err, want)
	}
}
