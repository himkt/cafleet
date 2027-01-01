package mux

import (
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
)

func (mux *Tmux) readLayout(windowID string) (*WindowLayout, error) {
	argv := mux.core.Argv(tmux, "list-panes", "-t", windowID, "-F", tmuxLayoutFormat)
	listing, err := mux.core.runner.Run(argv)
	if err != nil {
		var failure *RunFailure
		if errors.As(err, &failure) && failure.Kind == RunFailed && strings.Contains(failure.Detail, "can't find window") {
			return nil, nil
		}
		mapped, _ := mux.core.commandError(argv, err)
		return nil, mapped
	}
	return parseTmuxLayout(listing)
}

func parseTmuxLayout(listing string) (*WindowLayout, error) {
	invalid := func() error { return &Error{Message: fmt.Sprintf("unexpected tmux list-panes output: %q", listing)} }
	var panes []PaneRect
	var windowWidth, windowHeight int64
	for line := range strings.Lines(listing) {
		if row, newline := strings.CutSuffix(line, "\n"); newline {
			line = strings.TrimSuffix(row, "\r")
		}
		fields := strings.Split(line, "|")
		if len(fields) != 6 || !tmuxID(fields[0], '%') {
			return nil, invalid()
		}
		var numbers [5]int64
		for i, field := range fields[1:] {
			value, err := strconv.ParseInt(field, 10, 64)
			if err != nil {
				return nil, invalid()
			}
			numbers[i] = value
		}
		rows := numbers[4]
		if len(panes) != 0 && rows != windowHeight {
			return nil, invalid()
		}
		windowHeight = rows
		rect, err := NewRect(numbers[0], numbers[1], numbers[2], numbers[3])
		if err != nil {
			return nil, err
		}
		windowWidth = max(windowWidth, rect.Right())
		panes = append(panes, PaneRect{PaneID: fields[0], Rect: rect})
	}
	if len(panes) == 0 {
		return nil, invalid()
	}
	area, err := NewRect(0, 0, windowWidth, windowHeight)
	if err != nil {
		return nil, err
	}
	return &WindowLayout{Area: area, Panes: panes, Gap: 1}, nil
}

func (mux *Tmux) RestoreAfterClose(windowID string, managedPanes []string, directorPane *string) error {
	return mux.equalizeWindow(windowID, managedPanes, directorPane, nil)
}

func (mux *Tmux) equalizeWindow(windowID string, managed []string, director, changedPane *string) error {
	layout, err := mux.readLayout(windowID)
	if err != nil {
		return err
	}
	if layout == nil {
		if len(managed) == 0 {
			return nil
		}
		return tmuxMissingWindow(windowID)
	}
	if err := layout.FullyManaged(managed); err != nil {
		return err
	}
	columns, err := layout.Columns(director)
	if err != nil {
		return err
	}
	for _, column := range columns {
		if len(column) < 2 || changedPane != nil && !slices.ContainsFunc(column, func(pane PaneRect) bool { return pane.PaneID == *changedPane }) {
			continue
		}
		if _, err := mux.core.Run(mux.core.Argv(tmux, "select-layout", "-E", "-t", column[0].PaneID)); err != nil {
			return err
		}
	}
	return nil
}
