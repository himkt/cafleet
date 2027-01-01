package mux

import (
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
)

const herdrTestTab = "w1:t1"

func TestHerdrPaneProcessDistinguishesMissingPane(t *testing.T) {
	for _, tc := range []struct {
		name, result, failure string
		wantPID               int64
		wantError             bool
	}{
		{name: "valid", result: `{"process_info":{"shell_pid":47}}`, wantPID: 47},
		{name: "gone", failure: "pane_not_found"},
		{name: "wrong PID type", result: `{"process_info":{"shell_pid":"47"}}`, wantError: true},
		{name: "server unavailable", failure: "server_unavailable", wantError: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			args := herdrTestArgs("pane process-info --pane w1:p2")
			step := herdrTestReply(args, tc.result)
			if tc.failure != "" {
				step = herdrTestFailure(args, tc.failure)
			}
			pid, err := herdrTestAdapter(t, step).PaneProcess("w1:p2")
			if (err != nil) != tc.wantError || (tc.wantPID == 0 && pid != nil) || (tc.wantPID != 0 && (pid == nil || *pid != tc.wantPID)) {
				t.Fatalf("pane PID=%v error=%v, want PID %d and error=%t", pid, err, tc.wantPID, tc.wantError)
			}
		})
	}
}

func TestHerdrPaneContextRequiresMatchingNonblankIdentity(t *testing.T) {
	for _, tc := range []struct{ name, workspace, tab, pane string }{
		{"matches", "w1", herdrTestTab, "w1:p2"},
		{"blank workspace", " \t", herdrTestTab, "w1:p2"},
		{"blank tab", "w1", "", "w1:p2"},
		{"blank pane", "w1", herdrTestTab, " "},
		{"different pane", "w1", herdrTestTab, "w1:p3"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			step := herdrTestReply(herdrTestArgs("pane current --pane w1:p2"), herdrTestPane(t, tc.workspace, tc.tab, tc.pane))
			context, err := herdrTestAdapter(t, step).PaneContext("w1:p2")
			if tc.name == "matches" {
				want := PaneContext{Session: "w1", WindowID: herdrTestTab, PaneID: "w1:p2"}
				if err != nil || context == nil || *context != want {
					t.Fatalf("context=%+v error=%v, want %+v", context, err, want)
				}
			} else if err == nil || context != nil {
				t.Fatalf("invalid pane context=%+v error=%v", context, err)
			}
		})
	}
}

func TestHerdrWindowNameRequiresStructuredReplyForRequestedTab(t *testing.T) {
	const label = " agents | left \r\n"
	for _, tc := range []struct{ name, output, want string }{
		{"matching tab", `{"result":{"tab":{"tab_id":"w1:t1","label":" agents | left \r\n"}}}`, label},
		{"different tab", `{"result":{"tab":{"tab_id":"other","label":"agents"}}}`, ""},
		{"null result", `{"result":null}`, ""},
		{"plain output", "ok", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			mux := herdrTestAdapter(t, herdrTestStep{args: herdrTestArgs("tab get w1:t1"), output: tc.output})
			name, err := mux.WindowName(herdrTestTab)
			if name != tc.want || (err != nil) != (tc.want == "") {
				t.Fatalf("window name=%q error=%v, want %q", name, err, tc.want)
			}
		})
	}
}

func TestHerdrCaptureRequestsRecentUnwrappedANSI(t *testing.T) {
	const output = "old\r\nprompt\r\nstatus\r\n\r\n \r\n"
	mux := herdrTestAdapter(t, herdrTestStep{args: herdrTestArgs("pane read p --format ansi --source recent-unwrapped --lines 1002"), output: output})
	capture, err := CapturePane(mux, "p", 2)
	if err != nil || capture != "prompt\r\nstatus\r" {
		t.Fatalf("capture=%q error=%v", capture, err)
	}
}

func TestHerdrWindowLayoutRequiresUnzoomedRequestedTab(t *testing.T) {
	for _, tc := range []struct {
		name, session string
		zoomed        bool
	}{
		{"matching layout", "w1", false},
		{"foreign workspace", "other", false},
		{"zoomed tab", "w1", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			mux := herdrTestAdapter(t, herdrTestLayout(t, "a", tc.zoomed, []herdrTestLayoutPane{herdrTestRect("a", 0, 0, 120, 60)}, []herdrTestLayoutSplit{}))
			layout, err := mux.WindowLayout(tc.session, herdrTestTab, []string{"a"})
			if tc.session != "w1" || tc.zoomed {
				if err == nil || !strings.Contains(err.Error(), "different or zoomed layout") {
					t.Fatalf("invalid layout=%+v error=%v", layout, err)
				}
				return
			}
			area := Rect{Width: 120, Height: 60}
			if err != nil || layout.Area != area || layout.Gap != 0 || !slices.Equal(layout.Panes, []PaneRect{{PaneID: "a", Rect: area}}) {
				t.Fatalf("layout=%+v error=%v", layout, err)
			}
		})
	}
}

func TestHerdrKeyTargetRequiresOnePaneInRecordedWorkspaceAndTab(t *testing.T) {
	const pane = `{"pane_id":"new","workspace_id":"w1","tab_id":"w1:t1"}`
	tab, paneID := herdrTestTab, "new"
	placement := broker.Placement{Backend: "herdr", MuxSession: "w1", MuxServer: "work", MuxWindowID: &tab, MuxPaneID: &paneID}
	for _, tc := range []struct{ name, entries string }{
		{"one match", pane},
		{"duplicate", pane + "," + pane},
		{"moved tab", strings.Replace(pane, "w1:t1", "w1:t2", 1)},
		{"moved workspace", strings.Replace(pane, `"w1"`, `"w2"`, 1)},
		{"missing", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			step := herdrTestReply(herdrTestArgs("pane list"), `{"panes":[`+tc.entries+`]}`)
			step.timed = true
			mux := herdrTestAdapter(t, step)
			err := mux.CheckKeyTarget("new", placement, time.Now().Add(5*time.Second))
			if tc.name == "one match" {
				if err != nil {
					t.Fatal(err)
				}
			} else if err == nil || err.Error() != "press target context does not match the recorded placement" {
				t.Fatalf("placement error=%v", err)
			}
		})
	}
}

func TestHerdrSendKeysKeepsCanonicalKeysInSeparateArguments(t *testing.T) {
	keys, err := ParsePressKeys([]string{"A", ";", "Enter", "Ctrl+A"})
	if err != nil {
		t.Fatal(err)
	}
	mux := herdrTestAdapter(t, herdrTestStep{args: herdrTestArgs("pane send-keys new A semicolon enter ctrl+a"), timed: true})
	if err := mux.SendKeys("new", keys, time.Now().Add(5*time.Second)); err != nil {
		t.Fatal(err)
	}
}

func TestHerdrDetachedTabKeepsLabelsAndShellQuotesCommandWords(t *testing.T) {
	const cwd, label, name = "/work dir/$", "agents | left", "worker (Go)"
	create := []string{"tab", "create", "--workspace", "w1", "--cwd", cwd, "--label", label, "--no-focus"}
	run := []string{"pane", "run", "root", `run 'two words' 'a'"'"'b' '$HOME;ok' ''`}
	mux := herdrTestAdapter(t,
		herdrTestReply(create, `{"tab":{"tab_id":"t2"},"root_pane":{"pane_id":"root","workspace_id":"w1","tab_id":"t2"}}`),
		herdrTestStep{args: run},
		herdrTestStep{args: []string{"pane", "rename", "root", name}},
	)
	spawned, err := mux.SpawnMemberPane(NewWindowTarget{Session: "w1", WindowName: label}, name, cwd, []string{"run", "two words", "a'b", "$HOME;ok", ""})
	want := SpawnedPane{WindowID: "t2", PaneID: "root"}
	if err != nil || spawned != want {
		t.Fatalf("spawned=%+v error=%v, want %+v", spawned, err, want)
	}
}

func TestHerdrRefillRevalidatesLivePaneSetAndEqualizesChangedColumn(t *testing.T) {
	panes := []herdrTestLayoutPane{herdrTestRect("a", 0, 0, 60, 60), herdrTestRect("c", 60, 30, 60, 30), herdrTestRect("b", 60, 0, 60, 30)}
	splits := []herdrTestLayoutSplit{herdrTestSplit("right", 0, 0, 120, 60, 0.5), herdrTestSplit("down", 60, 0, 60, 60, 0.5)}
	target := herdrTestColumn(SplitBelow, "c", "a", "c", "b")
	t.Run("foreign pane aborts before split", func(t *testing.T) {
		foreign := slices.Clone(panes)
		foreign[1].PaneID = "foreign"
		mux := herdrTestAdapter(t, herdrTestLayout(t, "a", false, foreign, splits))
		_, err := mux.SpawnMemberPane(target, "worker", "/wd", []string{"run"})
		var failure *Error
		if !errors.As(err, &failure) || failure.Cleanup != nil {
			t.Fatalf("pre-split layout error=%v, want error before pane creation", err)
		}
	})
	t.Run("validated split", func(t *testing.T) {
		after := slices.Clone(panes)
		after[1].Rect.Height = 15
		after = append(after, herdrTestRect("new", 60, 45, 60, 15))
		afterSplits := append(slices.Clone(splits), herdrTestSplit("down", 60, 30, 60, 30, 0.5))
		mux := herdrTestAdapter(t,
			herdrTestLayout(t, "a", false, panes, splits),
			herdrTestReply(herdrTestArgs("pane split c --direction down --no-focus --cwd /wd"), herdrTestPane(t, "w1", herdrTestTab, "new")),
			herdrTestStep{args: herdrTestArgs("pane run new run")},
			herdrTestStep{args: herdrTestArgs("pane rename new worker")},
			herdrTestLayout(t, "new", false, after, afterSplits),
			herdrTestStep{args: herdrTestArgs("pane resize --pane c --direction up --amount 0.1667")},
		)
		spawned, err := mux.SpawnMemberPane(target, "worker", "/wd", []string{"run"})
		want := SpawnedPane{WindowID: herdrTestTab, PaneID: "new"}
		if err != nil || spawned != want {
			t.Fatalf("spawned=%+v error=%v, want %+v", spawned, err, want)
		}
	})
}

func TestHerdrIncompleteCreationReportsUnknownPaneCleanup(t *testing.T) {
	t.Run("split returns blank pane", func(t *testing.T) {
		mux := herdrTestAdapter(t,
			herdrTestSingleton(t),
			herdrTestReply(herdrTestArgs("pane split a --direction right --no-focus --cwd /wd"), `{"pane":{"pane_id":" "}}`),
		)
		_, err := mux.SpawnMemberPane(herdrTestColumn(SplitRightOf, "a", "a"), "worker", "/wd", []string{"run"})
		herdrTestAssertCleanup(t, err, CleanupUnknown, "", "")
	})
	t.Run("tab returns no root pane", func(t *testing.T) {
		mux := herdrTestAdapter(t,
			herdrTestReply(herdrTestArgs("tab create --workspace w1 --cwd /wd --label agents --no-focus"), `{"tab":{"tab_id":"t"}}`),
		)
		_, err := mux.SpawnMemberPane(NewWindowTarget{Session: "w1", WindowName: "agents"}, "worker", "/wd", []string{"run"})
		herdrTestAssertCleanup(t, err, CleanupUnknown, "", "")
	})
}

func TestHerdrRunFailureClosesOnlyOwnedPaneAndReportsRestorationFailure(t *testing.T) {
	for _, tc := range []struct {
		name, tab, detail, closeFailure string
		kind                            PaneCleanupKind
	}{
		{"moved pane", "w1:t2", "changed placement", "", CleanupAttempted},
		{"close refused", herdrTestTab, "close_denied", "close_denied", CleanupAttempted},
		{"restore refused after close", herdrTestTab, "restore_denied", "", CleanupClosedWithRestorationFailure},
	} {
		t.Run(tc.name, func(t *testing.T) {
			steps := []herdrTestStep{
				herdrTestSingleton(t),
				herdrTestReply(herdrTestArgs("pane split a --direction right --no-focus --cwd /wd"), herdrTestPane(t, "w1", herdrTestTab, "new")),
				herdrTestFailure(herdrTestArgs("pane run new run"), "run_denied"),
				herdrTestReply(herdrTestArgs("pane current --pane new"), herdrTestPane(t, "w1", tc.tab, "new")),
			}
			if tc.tab == herdrTestTab {
				closeArgs := herdrTestArgs("pane close new")
				if tc.closeFailure != "" {
					steps = append(steps, herdrTestFailure(closeArgs, tc.closeFailure))
				} else {
					steps = append(steps, herdrTestStep{args: closeArgs}, herdrTestFailure(herdrTestArgs("pane layout --pane a"), "restore_denied"))
				}
			}
			mux := herdrTestAdapter(t, steps...)
			_, err := mux.SpawnMemberPane(herdrTestColumn(SplitRightOf, "a", "a"), "worker", "/wd", []string{"run"})
			herdrTestAssertCleanup(t, err, tc.kind, "new", tc.detail)
			if !strings.Contains(err.Error(), "run_denied") {
				t.Fatalf("launch failure was lost: %v", err)
			}
		})
	}
}

func TestHerdrRestoreValidatesEntireResizePlanBeforeWriting(t *testing.T) {
	panes := []herdrTestLayoutPane{herdrTestRect("a", 0, 0, 120, 15), herdrTestRect("b", 0, 15, 120, 11), herdrTestRect("c", 0, 26, 120, 34)}
	first := herdrTestSplit("down", 0, 0, 120, 60, 0.25)
	second := herdrTestSplit("down", 0, 15, 120, 45, 0.25)
	t.Run("malformed later split issues no resize", func(t *testing.T) {
		missingRatio := second
		missingRatio.Ratio = 0
		mux := herdrTestAdapter(t, herdrTestLayout(t, "a", false, panes, []herdrTestLayoutSplit{first, missingRatio}))
		if err := mux.RestoreAfterClose(herdrTestTab, []string{"a", "b", "c"}, nil); err == nil {
			t.Fatal("accepted layout with a missing ratio")
		}
	})
	t.Run("resize failure surfaces", func(t *testing.T) {
		mux := herdrTestAdapter(t,
			herdrTestLayout(t, "a", false, panes, []herdrTestLayoutSplit{first, second}),
			herdrTestStep{args: herdrTestArgs("pane resize --pane a --direction down --amount 0.0833")},
			herdrTestFailure(herdrTestArgs("pane resize --pane b --direction down --amount 0.25"), "resize_failed"),
		)
		if err := mux.RestoreAfterClose(herdrTestTab, []string{"a", "b", "c"}, nil); err == nil || !strings.Contains(err.Error(), "resize_failed") {
			t.Fatalf("resize error=%v", err)
		}
	})
}

func TestHerdrCloseOfGonePaneStillRestoresSurvivor(t *testing.T) {
	mux := herdrTestAdapter(t,
		herdrTestFailure(herdrTestArgs("pane close b"), "pane_not_found"),
		herdrTestLayout(t, "a", false, []herdrTestLayoutPane{herdrTestRect("a", 0, 0, 72, 60)}, []herdrTestLayoutSplit{herdrTestSplit("right", 0, 0, 120, 60, 0.6)}),
		herdrTestStep{args: herdrTestArgs("pane resize --pane a --direction right --amount 0.4")},
		herdrTestSingleton(t),
		herdrTestFailure(herdrTestArgs("pane close a"), "server_unavailable"),
	)
	if err := mux.ClosePane("b"); err != nil {
		t.Fatal(err)
	}
	if err := mux.RestoreAfterClose(herdrTestTab, []string{"a"}, nil); err != nil {
		t.Fatal(err)
	}
	if err := mux.ClosePane("a"); err == nil || !strings.Contains(err.Error(), "server_unavailable") {
		t.Fatalf("close error=%v", err)
	}
}

func TestHerdrRestoreEqualizesBothColumnsOfRequestedTab(t *testing.T) {
	panes := []herdrTestLayoutPane{
		herdrTestRect("e", 60, 42, 60, 18), herdrTestRect("a", 0, 0, 60, 30), herdrTestRect("c", 0, 45, 60, 15),
		herdrTestRect("d", 60, 0, 60, 42), herdrTestRect("b", 0, 30, 60, 15),
	}
	splits := []herdrTestLayoutSplit{
		herdrTestSplit("right", 0, 0, 120, 60, 0.5), herdrTestSplit("down", 0, 30, 60, 30, 0.5),
		herdrTestSplit("down", 0, 0, 60, 60, 0.5), herdrTestSplit("down", 60, 0, 60, 60, 0.7),
	}
	mux := herdrTestAdapter(t,
		herdrTestLayout(t, "d", false, panes, splits),
		herdrTestStep{args: herdrTestArgs("pane resize --pane b --direction up --amount 0.1667")},
		herdrTestStep{args: herdrTestArgs("pane resize --pane e --direction up --amount 0.2")},
	)
	if err := mux.RestoreAfterClose(herdrTestTab, []string{"d", "a", "b", "c", "e"}, nil); err != nil {
		t.Fatal(err)
	}
}

type herdrTestStep struct {
	args   []string
	output string
	err    error
	timed  bool
}

type herdrTestRunner struct {
	t     *testing.T
	steps []herdrTestStep
}

func herdrTestAdapter(t *testing.T, steps ...herdrTestStep) *Herdr {
	t.Helper()
	runner := &herdrTestRunner{t: t, steps: steps}
	t.Cleanup(func() {
		if len(runner.steps) != 0 {
			t.Errorf("expected more herdr calls, next is %q", runner.steps[0].args)
		}
	})
	return NewHerdr(runner, "work")
}

func (*herdrTestRunner) BinaryExists(name string) bool { return name == "herdr" }

func (r *herdrTestRunner) Run(argv []string) (string, error) { return r.RunFor(argv, 0) }

func (r *herdrTestRunner) RunFor(argv []string, timeout time.Duration) (string, error) {
	r.t.Helper()
	if len(r.steps) == 0 {
		r.t.Fatalf("unexpected herdr call %q", argv)
	}
	step := r.steps[0]
	r.steps = r.steps[1:]
	want := append([]string{"herdr", "--session", "work"}, step.args...)
	if !slices.Equal(argv, want) {
		r.t.Fatalf("herdr argv=%q, want %q", argv, want)
	}
	if step.timed && (timeout <= 0 || timeout > 5*time.Second) {
		r.t.Fatalf("herdr argv=%q ran with timeout %v, want caller budget", argv, timeout)
	}
	return step.output, step.err
}

func herdrTestArgs(args string) []string { return strings.Fields(args) }

func herdrTestReply(args []string, result string) herdrTestStep {
	return herdrTestStep{args: args, output: `{"result":` + result + `}`}
}

func herdrTestFailure(args []string, code string) herdrTestStep {
	return herdrTestStep{args: args, err: &RunFailure{Kind: RunFailed, Detail: `{"error":{"code":"` + code + `"}}`}}
}

func herdrTestAssertCleanup(t *testing.T, err error, kind PaneCleanupKind, pane, detail string) {
	t.Helper()
	var failure *Error
	if !errors.As(err, &failure) {
		t.Fatalf("spawn error=%v, want mux error", err)
	}
	if cleanup := failure.Cleanup; cleanup == nil || cleanup.Kind != kind || cleanup.PaneID != pane || !strings.Contains(cleanup.Detail, detail) {
		t.Fatalf("cleanup=%+v, want kind %v pane %q detail containing %q", cleanup, kind, pane, detail)
	}
}

type herdrTestRectangle struct {
	X      int `json:"x"`
	Y      int `json:"y"`
	Width  int `json:"width"`
	Height int `json:"height"`
}

type herdrTestLayoutPane struct {
	PaneID string             `json:"pane_id"`
	Rect   herdrTestRectangle `json:"rect"`
}

type herdrTestLayoutSplit struct {
	Direction string             `json:"direction"`
	Ratio     float64            `json:"ratio,omitempty"`
	Rect      herdrTestRectangle `json:"rect"`
}

func herdrTestRect(id string, x, y, width, height int) herdrTestLayoutPane {
	return herdrTestLayoutPane{PaneID: id, Rect: herdrTestRectangle{x, y, width, height}}
}

func herdrTestSplit(direction string, x, y, width, height int, ratio float64) herdrTestLayoutSplit {
	return herdrTestLayoutSplit{Direction: direction, Ratio: ratio, Rect: herdrTestRectangle{x, y, width, height}}
}

func herdrTestLayout(t *testing.T, anchor string, zoomed bool, panes []herdrTestLayoutPane, splits []herdrTestLayoutSplit) herdrTestStep {
	t.Helper()
	return herdrTestReply([]string{"pane", "layout", "--pane", anchor}, herdrTestJSON(t, map[string]any{"layout": map[string]any{
		"workspace_id": "w1", "tab_id": herdrTestTab, "zoomed": zoomed, "area": herdrTestRectangle{Width: 120, Height: 60},
		"panes": panes, "splits": splits,
	}}))
}

func herdrTestSingleton(t *testing.T) herdrTestStep {
	t.Helper()
	return herdrTestLayout(t, "a", false, []herdrTestLayoutPane{herdrTestRect("a", 0, 0, 120, 60)}, []herdrTestLayoutSplit{})
}

func herdrTestPane(t *testing.T, workspace, tab, pane string) string {
	t.Helper()
	return herdrTestJSON(t, map[string]any{"pane": map[string]string{"pane_id": pane, "workspace_id": workspace, "tab_id": tab}})
}

func herdrTestJSON(t *testing.T, fields map[string]any) string {
	t.Helper()
	data, err := json.Marshal(fields)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func herdrTestColumn(direction SplitDirection, anchor string, managed ...string) ColumnTarget {
	director := "a"
	return ColumnTarget{Session: "w1", WindowID: herdrTestTab, ManagedPanes: managed, DirectorPane: &director, Split: ColumnSplit{Direction: direction, Anchor: anchor}}
}
