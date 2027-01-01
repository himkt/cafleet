//go:build darwin || linux

package lifecycle

import (
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/mux"
)

func TestMultiplexerDeletionHostFencesServerAndLivePaneBeforeClosing(t *testing.T) {
	for _, tc := range []struct{ name, placementServer, context, detail string }{
		{"different server", "other", "", "belongs to a different registered multiplexer server"},
		{"moved pane", "fixture", "main|@2|%12\n", "has changed placement"},
		{"matching pane then moved survivor", "fixture", "main|@1|%12\n", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			window, pane := "@1", "%12"
			placement := broker.Placement{Backend: "tmux", MuxServer: tc.placementServer, MuxSession: "main", MuxWindowID: &window, MuxPaneID: &pane}
			var steps []deleteTestMuxStep
			if tc.context != "" {
				steps = append(steps, deleteTestMuxStep{[]string{"display-message", "-p", "-t", "%12", "#{session_name}|#{window_id}|#{pane_id}"}, tc.context})
			}
			if tc.detail == "" {
				steps = append(steps, deleteTestMuxStep{[]string{"kill-pane", "-t", "%12"}, ""},
					deleteTestMuxStep{[]string{"display-message", "-p", "-t", "%11", "#{session_name}|#{window_id}|#{pane_id}"}, "elsewhere|@1|%11\n"})
			}
			runner := &deleteTestMuxRunner{t: t, steps: steps}
			h := NewMultiplexerDeletionHost(mux.CallerServer{Backend: "tmux", Name: "fixture"}, runner)
			err := h.ClosePane(placement, time.Now().Add(5*time.Second))
			deleteTestError(t, err, tc.detail)
			if err == nil {
				director := "%11"
				deleteTestError(t, h.RestoreLayout([]string{director}, &director), "changed placement")
			}
			if len(runner.steps) != 0 {
				t.Fatalf("missing native command %q", runner.steps[0].args)
			}
		})
	}
}

type deleteTestMuxStep struct {
	args  []string
	reply string
}

type deleteTestMuxRunner struct {
	t     *testing.T
	steps []deleteTestMuxStep
}

func (*deleteTestMuxRunner) BinaryExists(binary string) bool { return binary == "tmux" }

func (r *deleteTestMuxRunner) Run(args []string) (string, error) { return r.RunFor(args, 0) }

func (r *deleteTestMuxRunner) RunFor(args []string, timeout time.Duration) (string, error) {
	r.t.Helper()
	if len(r.steps) == 0 {
		r.t.Fatalf("unexpected native argv %q", args)
	}
	step := r.steps[0]
	r.steps = r.steps[1:]
	want := append([]string{"tmux", "-S", "fixture"}, step.args...)
	if !slices.Equal(args, want) || timeout <= 0 || timeout > 5*time.Second {
		r.t.Fatalf("native argv=%q timeout=%v, want %q within deadline", args, timeout, want)
	}
	return step.reply, nil
}

func deleteTestError(t *testing.T, err error, detail string) {
	t.Helper()
	if detail == "" && err == nil || detail != "" && err != nil && strings.Contains(err.Error(), detail) {
		return
	}
	t.Fatalf("error=%v, want %q", err, detail)
}
