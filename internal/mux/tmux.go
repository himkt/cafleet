package mux

import (
	"fmt"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/broker"
)

const (
	tmuxPaneContextFormat = "#{session_name}|#{window_id}|#{pane_id}"
	tmuxPaneProcessFormat = "#{pane_id}|#{pane_pid}"
	tmuxLayoutFormat      = "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"
)

type Tmux struct {
	core Core
}

func NewTmux(runner CommandRunner, socket string) *Tmux {
	return &Tmux{core: NewCore(CallerServer{Backend: tmux, Name: socket}, runner, tmuxPaneGone, time.Now)}
}

func tmuxPaneGone(stderr string) bool {
	stderr = strings.ToLower(stderr)
	return strings.Contains(stderr, "can't find pane") || strings.Contains(stderr, "no such pane")
}

func (mux *Tmux) display(pane, format string) (string, error) {
	return mux.core.Run(mux.core.Argv(tmux, "display-message", "-p", "-t", pane, format))
}

func (mux *Tmux) PaneContext(pane string) (*PaneContext, error) {
	out, err := mux.display(pane, tmuxPaneContextFormat)
	if err != nil {
		return nil, err
	}
	return parseTmuxPaneContext(out, pane)
}

func parseTmuxPaneContext(out, pane string) (*PaneContext, error) {
	fields := strings.SplitN(strings.TrimSpace(out), "|", 3)
	if len(fields) != 3 {
		return nil, unexpectedTmuxOutput(out)
	}
	if fields[0] == "" || fields[1] == "" || fields[2] != pane {
		return nil, nil
	}
	return &PaneContext{PaneID: pane, Session: fields[0], WindowID: fields[1]}, nil
}

func (mux *Tmux) PaneProcess(pane string) (*int64, error) {
	out, err := mux.display(pane, tmuxPaneProcessFormat)
	if err != nil {
		return nil, err
	}
	return parseTmuxPaneProcess(out, pane)
}

func parseTmuxPaneProcess(out, pane string) (*int64, error) {
	echoed, value, ok := strings.Cut(strings.TrimSpace(out), "|")
	if !ok {
		return nil, unexpectedTmuxOutput(out)
	}
	if echoed != pane {
		return nil, nil
	}
	pid, err := strconv.ParseInt(value, 10, 64)
	if err != nil || pid <= 0 {
		return nil, unexpectedTmuxOutput(out)
	}
	return &pid, nil
}

func (mux *Tmux) WindowName(windowID string) (string, error) {
	out, err := mux.display(windowID, "#{window_id}|#{window_name}")
	if err != nil {
		return "", err
	}
	line, newline := strings.CutSuffix(out, "\n")
	echoed, name, separator := strings.Cut(line, "|")
	if !newline || !separator || echoed != windowID {
		return "", unexpectedTmuxOutput(out)
	}
	return name, nil
}

func (mux *Tmux) CheckKeyTarget(pane string, placement broker.Placement, deadline time.Time) error {
	mismatch := &Error{Message: "press target context does not match the recorded placement"}
	if placement.MuxWindowID == nil || *placement.MuxWindowID == "" || placement.MuxSession == "" || pane == "" {
		return mismatch
	}
	remaining := deadline.Sub(mux.core.now())
	if remaining <= 0 {
		return &Error{Message: "operation exceeded its deadline"}
	}
	argv := mux.core.Argv(tmux, "display-message", "-p", "-t", pane, "#{pane_id}|#{window_id}|#{session_name}")
	out, err := mux.core.runner.RunFor(argv, remaining)
	if err != nil {
		failure, _ := mux.core.commandError(argv, err)
		return failure
	}
	parts := strings.SplitN(strings.TrimSpace(out), "|", 3)
	if !slices.Equal(parts, []string{pane, *placement.MuxWindowID, placement.MuxSession}) {
		return mismatch
	}
	return nil
}

func (mux *Tmux) SendKeys(pane string, keys PressKeys, deadline time.Time) error {
	argv := mux.core.Argv(tmux, "send-keys", "-t", pane)
	return mux.core.SendKeys(append(argv, keys.TmuxArguments()...), deadline)
}

func (mux *Tmux) ReadPane(pane string, fetchDepth uint64) (string, error) {
	return mux.core.Run(mux.core.Argv(tmux, "capture-pane", "-p", "-e", "-t", pane, "-S", "-"+strconv.FormatUint(fetchDepth, 10)))
}

func (mux *Tmux) ClosePane(pane string) error {
	return mux.core.RunToleratingMissing(mux.core.Argv(tmux, "kill-pane", "-t", pane))
}

func (mux *Tmux) WindowLayout(session, windowID string, anchors []string) (WindowLayout, error) {
	if len(anchors) == 0 || anchors[0] == "" {
		return WindowLayout{}, &Error{Message: "an occupied window requires an anchor pane"}
	}
	if err := RequirePaneContext(mux, PaneContext{PaneID: anchors[0], Session: session, WindowID: windowID}); err != nil {
		return WindowLayout{}, err
	}
	layout, err := mux.readLayout(windowID)
	if err != nil {
		return WindowLayout{}, err
	}
	if layout == nil {
		return WindowLayout{}, tmuxMissingWindow(windowID)
	}
	return *layout, nil
}

func (mux *Tmux) SpawnMemberPane(target PaneTarget, paneName, cwd string, command []string) (SpawnedPane, error) {
	var spawned SpawnedPane
	var session string
	var column *ColumnTarget
	var err error
	switch target := target.(type) {
	case ColumnTarget:
		column, session = &target, target.Session
		spawned, err = mux.splitPane(target, command)
	case NewWindowTarget:
		session = target.Session
		spawned, err = mux.newWindow(target, cwd, command)
	case *ColumnTarget:
		if target == nil {
			return SpawnedPane{}, &Error{Message: "tmux pane target is required"}
		}
		return mux.SpawnMemberPane(*target, paneName, cwd, command)
	case *NewWindowTarget:
		if target == nil {
			return SpawnedPane{}, &Error{Message: "tmux pane target is required"}
		}
		return mux.SpawnMemberPane(*target, paneName, cwd, command)
	default:
		return SpawnedPane{}, &Error{Message: "tmux pane target is required"}
	}
	if err != nil {
		return SpawnedPane{}, err
	}
	if err := RequirePaneContext(mux, PaneContext{PaneID: spawned.PaneID, Session: session, WindowID: spawned.WindowID}); err != nil {
		return SpawnedPane{}, tmuxUnknownPane(err.Error())
	}
	_, _ = mux.core.Run(mux.core.Argv(tmux, "select-pane", "-t", spawned.PaneID, "-T", paneName))
	if column != nil {
		managed := append(slices.Clone(column.ManagedPanes), spawned.PaneID)
		if err := mux.equalizeWindow(spawned.WindowID, managed, column.DirectorPane, &spawned.PaneID); err != nil {
			fmt.Fprintf(os.Stderr, "window %s could not be equalized: %v\n", spawned.WindowID, err)
		}
	}
	return spawned, nil
}

func (mux *Tmux) splitPane(column ColumnTarget, command []string) (SpawnedPane, error) {
	layout, err := mux.WindowLayout(column.Session, column.WindowID, column.ManagedPanes)
	if err == nil {
		err = layout.ValidateSplit(column.ManagedPanes, column.DirectorPane, column.Split, tmux)
	}
	if err != nil {
		return SpawnedPane{}, &Error{Message: fmt.Sprintf("window %s failed split revalidation: %v. Check its registered panes and restore a supported layout, then retry", column.WindowID, err)}
	}
	args := mux.core.Argv(tmux, "split-window")
	switch column.Split.Direction {
	case SplitBelow:
		args = append(args, "-v")
	case SplitRightOf:
		args = append(args, "-h", "-f", "-l", "50%")
	default:
		return SpawnedPane{}, &Error{Message: "invalid tmux pane split direction"}
	}
	args = append(args, "-d", "-t", column.Split.Anchor, "-P", "-F", "#{pane_id}")
	out, err := mux.core.RunCreatingPane(append(args, command...))
	if err != nil {
		return SpawnedPane{}, err
	}
	pane := strings.TrimSpace(out)
	if !tmuxID(pane, '%') {
		return SpawnedPane{}, tmuxUnknownPane("tmux split-window returned an invalid pane ID")
	}
	if slices.Contains(column.ManagedPanes, pane) {
		return SpawnedPane{}, tmuxUnknownPane("tmux split returned a managed pane ID")
	}
	return SpawnedPane{PaneID: pane, WindowID: column.WindowID}, nil
}

func (mux *Tmux) newWindow(target NewWindowTarget, cwd string, command []string) (SpawnedPane, error) {
	args := mux.core.Argv(tmux, "new-window", "-d", "-t", target.Session+":", "-n", target.WindowName,
		"-c", cwd, "-P", "-F", "#{window_id}|#{pane_id}")
	out, err := mux.core.RunCreatingPane(append(args, command...))
	if err != nil {
		return SpawnedPane{}, err
	}
	window, pane, separator := strings.Cut(strings.TrimSpace(out), "|")
	if !separator || !tmuxID(window, '@') || !tmuxID(pane, '%') {
		return SpawnedPane{}, tmuxUnknownPane(fmt.Sprintf("unexpected tmux new-window output: %q", out))
	}
	return SpawnedPane{WindowID: window, PaneID: pane}, nil
}

func tmuxUnknownPane(message string) error {
	return &Error{Message: message, Cleanup: &PaneCleanup{Kind: CleanupUnknown}}
}

func tmuxMissingWindow(windowID string) error {
	return &Error{Message: "missing tmux window " + windowID}
}

func tmuxID(id string, prefix byte) bool {
	return len(id) > 1 && id[0] == prefix && !strings.ContainsFunc(id[1:], func(r rune) bool { return r < '0' || r > '9' })
}
