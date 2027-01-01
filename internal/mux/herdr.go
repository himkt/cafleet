package mux

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/broker"
)

type Herdr struct {
	core Core
}

func NewHerdr(runner CommandRunner, session string) *Herdr {
	server := CallerServer{Backend: herdr, Name: session}
	return &Herdr{core: NewCore(server, runner, herdrPaneGone, time.Now)}
}

func (h *Herdr) PaneContext(pane string) (*PaneContext, error) {
	result, err := h.readPaneResult("current", pane)
	if err != nil || result == nil {
		return nil, err
	}
	context, err := herdrPaneContext(result, pane)
	if err != nil {
		return nil, &Error{Message: err.Error()}
	}
	return context, nil
}

func (h *Herdr) PaneProcess(pane string) (*int64, error) {
	result, err := h.readPaneResult("process-info", pane)
	if err != nil || result == nil {
		return nil, err
	}
	var pid *int64
	process := callerJSONObject(result["process_info"])
	if err := json.Unmarshal(process["shell_pid"], &pid); err != nil || pid == nil {
		return nil, herdrErrorf("herdr pane process-info missing 'shell_pid' field")
	}
	return pid, nil
}

func (h *Herdr) WindowName(windowID string) (string, error) {
	result, err := h.runJSON("tab", "get", windowID)
	if err != nil {
		return "", err
	}
	tab := callerJSONObject(result["tab"])
	id, err := herdrString(tab, "tab get", "tab_id")
	if err != nil {
		return "", err
	}
	if id != windowID {
		return "", herdrErrorf("herdr tab get returned tab %q, expected %q", id, windowID)
	}
	return herdrString(tab, "tab get", "label")
}

func (h *Herdr) ReadPane(pane string, fetchDepth uint64) (string, error) {
	return h.core.Run(h.core.Argv(herdr, "pane", "read", pane,
		"--format", "ansi", "--source", "recent-unwrapped", "--lines", strconv.FormatUint(fetchDepth, 10)))
}

func (h *Herdr) ClosePane(pane string) error {
	return h.core.RunToleratingMissing(h.core.Argv(herdr, "pane", "close", pane))
}

func (h *Herdr) CheckKeyTarget(pane string, placement broker.Placement, deadline time.Time) error {
	remaining := deadline.Sub(h.core.now())
	if remaining <= 0 {
		return herdrErrorf("operation exceeded its deadline")
	}
	argv := h.core.Argv(herdr, "pane", "list")
	out, err := h.core.runner.RunFor(argv, remaining)
	if err != nil {
		cause, _ := h.core.commandError(argv, err)
		return cause
	}
	result, err := parseHerdrEnvelope(out)
	if err != nil {
		return err
	}
	panes, err := herdrArray(result, "pane list", "panes")
	if err != nil {
		return err
	}
	matches := 0
	for _, raw := range panes {
		fields := callerJSONObject(raw)
		id, err := herdrString(fields, "pane list", "pane_id")
		if err != nil {
			return err
		}
		workspace, err := herdrString(fields, "pane list", "workspace_id")
		if err != nil {
			return err
		}
		tab, err := herdrString(fields, "pane list", "tab_id")
		if err != nil {
			return err
		}
		if id == pane {
			if placement.MuxWindowID == nil || tab != *placement.MuxWindowID || workspace != placement.MuxSession {
				return herdrErrorf(herdrPlacementMismatch)
			}
			matches++
		}
	}
	if matches != 1 {
		return herdrErrorf(herdrPlacementMismatch)
	}
	return nil
}

const herdrPlacementMismatch = "press target context does not match the recorded placement"

func (h *Herdr) SendKeys(pane string, keys PressKeys, deadline time.Time) error {
	argv := h.core.Argv(herdr, "pane", "send-keys", pane)
	return h.core.SendKeys(append(argv, keys.HerdrArguments()...), deadline)
}

type herdrSpawn struct {
	SpawnedPane
	session   string
	survivors []string
	director  *string
}

func (h *Herdr) SpawnMemberPane(target PaneTarget, paneName, cwd string, command []string) (SpawnedPane, error) {
	spawned, err := h.createMemberPane(target, cwd)
	if err != nil {
		return SpawnedPane{}, err
	}
	owned := OwnPane(spawned.PaneID, func(id string) (error, error) {
		placement := PaneContext{PaneID: id, Session: spawned.session, WindowID: spawned.WindowID}
		if err := CloseOwnedPane(h, placement); err != nil {
			return nil, err
		}
		return h.restoreManagedTab(spawned.WindowID, spawned.survivors, spawned.director, &spawned.session), nil
	})
	if _, err := h.core.Run(h.core.Argv(herdr, "pane", "run", spawned.PaneID, herdrShellCommand(command))); err != nil {
		return SpawnedPane{}, herdrCleanupError(err, owned.Rollback())
	}
	owned.Finish()
	_, _ = h.core.Run(h.core.Argv(herdr, "pane", "rename", spawned.PaneID, paneName))
	if len(spawned.survivors) != 0 {
		if err := h.equalizeAfterSpawn(spawned); err != nil {
			fmt.Fprintf(os.Stderr, "window %s could not be equalized: %v\n", spawned.WindowID, err)
		}
	}
	return spawned.SpawnedPane, nil
}

func (h *Herdr) createMemberPane(target PaneTarget, cwd string) (herdrSpawn, error) {
	switch target := target.(type) {
	case ColumnTarget:
		return h.splitMemberPane(target, cwd)
	case *ColumnTarget:
		if target != nil {
			return h.splitMemberPane(*target, cwd)
		}
	case NewWindowTarget:
		return h.createTab(target, cwd)
	case *NewWindowTarget:
		if target != nil {
			return h.createTab(*target, cwd)
		}
	}
	return herdrSpawn{}, herdrErrorf("invalid herdr pane target")
}

func (h *Herdr) splitMemberPane(column ColumnTarget, cwd string) (herdrSpawn, error) {
	layout, err := h.WindowLayout(column.Session, column.WindowID, column.ManagedPanes)
	if err == nil {
		err = layout.ValidateSplit(column.ManagedPanes, column.DirectorPane, column.Split, herdr)
	}
	if err != nil {
		return herdrSpawn{}, herdrErrorf("window %s failed split revalidation: %v. Check its registered panes and restore a supported layout, then retry", column.WindowID, err)
	}
	direction := "right"
	if column.Split.Direction == SplitBelow {
		direction = "down"
	}
	result, err := h.createPaneResult("pane", "split", column.Split.Anchor, "--direction", direction, "--no-focus", "--cwd", cwd)
	if err != nil {
		return herdrSpawn{}, err
	}
	pane, err := h.verifyCreatedPane(callerJSONObject(result["pane"]), "pane split", column.Session, column.WindowID)
	if err != nil {
		return herdrSpawn{}, herdrUnknownPane(err)
	}
	if pane == column.Split.Anchor {
		return herdrSpawn{}, herdrUnknownPane(herdrErrorf("herdr split returned its anchor pane"))
	}
	if slices.Contains(column.ManagedPanes, pane) {
		return herdrSpawn{}, herdrUnknownPane(herdrErrorf("herdr split returned a managed pane ID"))
	}
	return herdrSpawn{
		SpawnedPane: SpawnedPane{PaneID: pane, WindowID: column.WindowID},
		session:     column.Session, survivors: column.ManagedPanes, director: column.DirectorPane,
	}, nil
}

func (h *Herdr) createTab(target NewWindowTarget, cwd string) (herdrSpawn, error) {
	result, err := h.createPaneResult("tab", "create", "--workspace", target.Session, "--cwd", cwd, "--label", target.WindowName, "--no-focus")
	if err != nil {
		return herdrSpawn{}, err
	}
	window, err := herdrString(callerJSONObject(result["tab"]), "tab create", "tab_id")
	if err != nil {
		return herdrSpawn{}, herdrUnknownPane(err)
	}
	if strings.TrimSpace(window) == "" {
		return herdrSpawn{}, herdrUnknownPane(herdrErrorf("herdr tab create returned a blank ID"))
	}
	pane, err := h.verifyCreatedPane(callerJSONObject(result["root_pane"]), "tab create", target.Session, window)
	if err != nil {
		return herdrSpawn{}, herdrUnknownPane(err)
	}
	return herdrSpawn{SpawnedPane: SpawnedPane{PaneID: pane, WindowID: window}, session: target.Session}, nil
}

func (h *Herdr) verifyCreatedPane(pane herdrObject, action, session, window string) (string, error) {
	id, err := herdrString(pane, action, "pane_id")
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(id) == "" {
		return "", herdrErrorf("herdr %s returned an empty pane ID", action)
	}
	workspace, hasWorkspace := pane["workspace_id"]
	tab, hasTab := pane["tab_id"]
	if !hasWorkspace && !hasTab {
		if err := RequirePaneContext(h, PaneContext{PaneID: id, Session: session, WindowID: window}); err != nil {
			return "", err
		}
		return id, nil
	}
	workspaceID, goodWorkspace := callerJSONString(workspace)
	tabID, goodTab := callerJSONString(tab)
	if !goodWorkspace || !goodTab || workspaceID != session || tabID != window {
		return "", herdrErrorf("herdr %s returned a pane outside window %s", action, window)
	}
	return id, nil
}

func (h *Herdr) runJSON(args ...string) (herdrObject, error) {
	out, err := h.core.Run(h.core.Argv(herdr, args...))
	if err != nil {
		return nil, err
	}
	return parseHerdrEnvelope(out)
}

func (h *Herdr) createPaneResult(args ...string) (herdrObject, error) {
	out, err := h.core.RunCreatingPane(h.core.Argv(herdr, args...))
	if err != nil {
		return nil, err
	}
	result, err := parseHerdrEnvelope(out)
	if err != nil {
		return nil, herdrUnknownPane(err)
	}
	return result, nil
}

func (h *Herdr) readPaneResult(action, pane string) (herdrObject, error) {
	argv := h.core.Argv(herdr, "pane", action, "--pane", pane)
	out, err := h.core.runner.Run(argv)
	if err == nil {
		return parseHerdrEnvelope(out)
	}
	var failure *RunFailure
	if errors.As(err, &failure) && failure.Kind == RunFailed && herdrPaneGone(failure.Detail) {
		return nil, nil
	}
	cause, _ := h.core.commandError(argv, err)
	return nil, cause
}

type herdrObject = map[string]jsontext.Value

func parseHerdrEnvelope(out string) (herdrObject, error) {
	if !jsontext.Value(out).IsValid(jsontext.AllowDuplicateNames(true)) {
		return nil, herdrErrorf("herdr returned non-JSON output: %q", out)
	}
	result := callerJSONObject(callerJSONObject([]byte(out))["result"])
	if result == nil {
		return nil, herdrErrorf("herdr output missing 'result' object: %q", out)
	}
	return result, nil
}

func herdrPaneGone(stderr string) bool {
	payload := callerJSONObject([]byte(stderr))
	code, _ := callerJSONString(callerJSONObject(payload["error"])["code"])
	return code == "pane_not_found"
}

func herdrString(fields herdrObject, context, key string) (string, error) {
	value, ok := callerJSONString(fields[key])
	if !ok {
		return "", herdrErrorf("herdr %s missing '%s' field", context, key)
	}
	return value, nil
}

func herdrArray(fields herdrObject, context, key string) ([]jsontext.Value, error) {
	var values []jsontext.Value
	if err := json.Unmarshal(fields[key], &values, jsontext.AllowDuplicateNames(true)); err != nil || values == nil {
		return nil, herdrErrorf("herdr %s missing '%s' field", context, key)
	}
	return values, nil
}

func herdrShellCommand(words []string) string {
	quoted := make([]string, len(words))
	for i, word := range words {
		if word != "" && strings.IndexFunc(word, func(r rune) bool {
			return !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || strings.ContainsRune("_@%+=:,./-", r))
		}) == -1 {
			quoted[i] = word
		} else {
			quoted[i] = "'" + strings.ReplaceAll(word, "'", `'"'"'`) + "'"
		}
	}
	return strings.Join(quoted, " ")
}

func herdrErrorf(format string, args ...any) *Error {
	return &Error{Message: fmt.Sprintf(format, args...)}
}

func herdrCleanupError(err error, cleanup PaneCleanup) *Error {
	return &Error{Message: err.Error(), Cleanup: &cleanup}
}

func herdrUnknownPane(err error) *Error {
	return herdrCleanupError(err, PaneCleanup{Kind: CleanupUnknown})
}
