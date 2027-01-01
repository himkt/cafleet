package mux

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"math"
	"slices"
	"strconv"
)

type herdrTabLayout struct {
	fields    herdrObject
	workspace string
}

func (h *Herdr) readTabLayout(anchor, tab string, workspace *string) (herdrTabLayout, error) {
	result, err := h.runJSON("pane", "layout", "--pane", anchor)
	if err != nil {
		return herdrTabLayout{}, err
	}
	fields := callerJSONObject(result["layout"])
	actualWorkspace, err := herdrString(fields, "pane layout", "workspace_id")
	if err != nil {
		return herdrTabLayout{}, err
	}
	different := func() error {
		return herdrErrorf("herdr pane %s returned a different or zoomed layout for tab %s", anchor, tab)
	}
	if actualWorkspace == "" || workspace != nil && actualWorkspace != *workspace {
		return herdrTabLayout{}, different()
	}
	actualTab, err := herdrString(fields, "pane layout", "tab_id")
	if err != nil {
		return herdrTabLayout{}, err
	}
	if actualTab != tab || string(fields["zoomed"]) == "true" {
		return herdrTabLayout{}, different()
	}
	return herdrTabLayout{fields: fields, workspace: actualWorkspace}, nil
}

func (h *Herdr) WindowLayout(session, windowID string, anchors []string) (WindowLayout, error) {
	if len(anchors) == 0 {
		return WindowLayout{}, herdrErrorf("an occupied herdr tab requires an anchor pane")
	}
	native, err := h.readTabLayout(anchors[0], windowID, &session)
	if err != nil {
		return WindowLayout{}, err
	}
	layout, err := native.geometry()
	if err != nil {
		return WindowLayout{}, err
	}
	splits, err := native.splits()
	if err != nil {
		return WindowLayout{}, err
	}
	shared, err := layout.Shared(anchors)
	if err != nil {
		return WindowLayout{}, err
	}
	if !shared {
		if _, err := herdrEqualizationPlan(layout, splits, nil, nil); err != nil {
			return WindowLayout{}, err
		}
	}
	return layout, nil
}

func (native herdrTabLayout) geometry() (WindowLayout, error) {
	area, err := herdrRectangle(native.fields["area"])
	if err != nil {
		return WindowLayout{}, err
	}
	rawPanes, err := herdrArray(native.fields, "pane layout", "panes")
	if err != nil {
		return WindowLayout{}, err
	}
	panes := make([]PaneRect, 0, len(rawPanes))
	for _, raw := range rawPanes {
		pane := callerJSONObject(raw)
		id, err := herdrString(pane, "pane layout", "pane_id")
		if err != nil {
			return WindowLayout{}, err
		}
		rect, err := herdrRectangle(pane["rect"])
		if err != nil {
			return WindowLayout{}, err
		}
		panes = append(panes, PaneRect{PaneID: id, Rect: rect})
	}
	return WindowLayout{Area: area, Panes: panes}, nil
}

func (native herdrTabLayout) splits() ([]jsontext.Value, error) {
	return herdrArray(native.fields, "pane layout", "splits")
}

func herdrRectangle(raw jsontext.Value) (Rect, error) {
	fields := callerJSONObject(raw)
	var coordinates [4]int64
	for i, key := range [...]string{"x", "y", "width", "height"} {
		var value *int64
		if err := json.Unmarshal(fields[key], &value); err != nil || value == nil {
			return Rect{}, herdrErrorf("herdr pane layout missing integer %s", key)
		}
		coordinates[i] = *value
	}
	return NewRect(coordinates[0], coordinates[1], coordinates[2], coordinates[3])
}

func (h *Herdr) RestoreAfterClose(windowID string, managedPanes []string, directorPane *string) error {
	return h.restoreManagedTab(windowID, managedPanes, directorPane, nil)
}

func (h *Herdr) restoreManagedTab(tab string, managed []string, director, workspace *string) error {
	if len(managed) == 0 {
		return h.requireEmptyTab(tab)
	}
	anchor := managed[0]
	native, err := h.readTabLayout(anchor, tab, workspace)
	if err != nil {
		return err
	}
	layout, err := native.geometry()
	if err != nil {
		return err
	}
	if err := layout.FullyManaged(managed); err != nil {
		return err
	}
	splits, err := native.splits()
	if err != nil {
		return err
	}
	if len(layout.Panes) == 1 && len(splits) == 1 && layout.Panes[0].Rect != layout.Area {
		return h.restoreLonePane(layout, splits[0], anchor, tab, native.workspace, managed, director)
	}
	return h.equalizeColumns(layout, splits, director, nil)
}

func (h *Herdr) requireEmptyTab(tab string) error {
	result, err := h.runJSON("pane", "list")
	if err != nil {
		return err
	}
	panes, err := herdrArray(result, "pane list", "panes")
	if err != nil {
		return err
	}
	for _, pane := range panes {
		id, err := herdrString(callerJSONObject(pane), "pane list", "tab_id")
		if err != nil {
			return err
		}
		if id == tab {
			return herdrErrorf("live window contains unrelated panes")
		}
	}
	return nil
}

func (h *Herdr) restoreLonePane(layout WindowLayout, raw jsontext.Value, anchor, tab, workspace string, managed []string, director *string) error {
	split, err := parseHerdrLayoutSplit(raw)
	if err != nil {
		return err
	}
	pane := layout.Panes[0]
	area := layout.Area
	expectedRight := float64(area.X) + float64(area.Width)*split.ratio
	if split.down || split.rect != area || pane.Rect.X != area.X || pane.Rect.Y != area.Y || pane.Rect.Height != area.Height ||
		pane.Rect.Width >= area.Width || math.Abs(float64(pane.Rect.Right())-expectedRight) > 1 {
		return herdrErrorf("herdr sole survivor has an unsupported residual split")
	}
	if delta := herdrRoundRatio(1 - split.ratio); delta > 0 {
		if err := h.resize(herdrResize{pane: pane.PaneID, direction: "right", amount: delta}); err != nil {
			return err
		}
	} else {
		return herdrErrorf("herdr sole survivor has no resizable residual split")
	}
	restoredNative, err := h.readTabLayout(anchor, tab, &workspace)
	if err != nil {
		return err
	}
	restored, err := restoredNative.geometry()
	if err != nil {
		return err
	}
	if err := restored.FullyManaged(managed); err != nil {
		return err
	}
	_, err = restored.Columns(director)
	return err
}

func (h *Herdr) equalizeAfterSpawn(spawned herdrSpawn) error {
	native, err := h.readTabLayout(spawned.PaneID, spawned.WindowID, &spawned.session)
	if err != nil {
		return err
	}
	layout, err := native.geometry()
	if err != nil {
		return err
	}
	managed := append(slices.Clone(spawned.survivors), spawned.PaneID)
	if err := layout.FullyManaged(managed); err != nil {
		return err
	}
	splits, err := native.splits()
	if err != nil {
		return err
	}
	return h.equalizeColumns(layout, splits, spawned.director, &spawned.PaneID)
}

type herdrResize struct {
	pane, direction string
	amount          float64
}

func (h *Herdr) equalizeColumns(layout WindowLayout, splits []jsontext.Value, director, changed *string) error {
	plan, err := herdrEqualizationPlan(layout, splits, director, changed)
	if err != nil {
		return err
	}
	for _, step := range plan {
		if err := h.resize(step); err != nil {
			return err
		}
	}
	return nil
}

func (h *Herdr) resize(step herdrResize) error {
	amount := strconv.FormatFloat(step.amount, 'f', -1, 64)
	_, err := h.core.Run(h.core.Argv(herdr, "pane", "resize", "--pane", step.pane, "--direction", step.direction, "--amount", amount))
	return err
}

func herdrEqualizationPlan(layout WindowLayout, raw []jsontext.Value, director, changed *string) ([]herdrResize, error) {
	columns, err := layout.Columns(director)
	if err != nil {
		return nil, err
	}
	splits := make([]herdrLayoutSplit, 0, len(raw))
	var horizontal []herdrLayoutSplit
	for _, value := range raw {
		split, err := parseHerdrLayoutSplit(value)
		if err != nil {
			return nil, err
		}
		splits = append(splits, split)
		if !split.down {
			horizontal = append(horizontal, split)
		}
	}
	if len(splits) != len(layout.Panes)-1 || !herdrIndependentStacks(layout.Area, columns, horizontal) {
		return nil, herdrErrorf("herdr split tree does not form independent stacks")
	}
	var plan []herdrResize
	for _, column := range columns {
		var columnPlan []herdrResize
		if err := herdrPlanColumn(column, splits, &columnPlan); err != nil {
			return nil, err
		}
		if changed == nil || slices.ContainsFunc(column, func(pane PaneRect) bool { return pane.PaneID == *changed }) {
			plan = append(plan, columnPlan...)
		}
	}
	return plan, nil
}

func herdrIndependentStacks(area Rect, columns [][]PaneRect, horizontal []herdrLayoutSplit) bool {
	if len(columns) == 1 {
		return len(horizontal) == 0
	}
	if len(columns) != 2 || len(horizontal) != 1 {
		return false
	}
	root := horizontal[0]
	divider := float64(area.X) + float64(area.Width)*root.ratio
	return root.rect == area && math.Abs(float64(columns[0][0].Rect.Right())-divider) <= 1
}

func herdrPlanColumn(panes []PaneRect, splits []herdrLayoutSplit, plan *[]herdrResize) error {
	if len(panes) < 2 {
		return nil
	}
	bounds := panes[0].Rect
	bounds.Height = panes[len(panes)-1].Rect.Bottom() - bounds.Y
	split, err := herdrColumnSplit(bounds, splits)
	if err != nil {
		return err
	}
	separator := float64(bounds.Y) + float64(bounds.Height)*split.ratio
	middle, distance := 1, math.Abs(float64(panes[1].Rect.Y)-separator)
	for i := 2; i < len(panes); i++ {
		if next := math.Abs(float64(panes[i].Rect.Y) - separator); next < distance {
			middle, distance = i, next
		}
	}
	if distance > 1 {
		return herdrErrorf("herdr split ratio does not match the live stack")
	}
	delta := herdrRoundRatio(float64(middle)/float64(len(panes)) - split.ratio)
	switch {
	case delta >= 1e-3:
		*plan = append(*plan, herdrResize{pane: panes[middle-1].PaneID, direction: "down", amount: delta})
	case delta <= -1e-3:
		*plan = append(*plan, herdrResize{pane: panes[middle].PaneID, direction: "up", amount: -delta})
	}
	if err := herdrPlanColumn(panes[:middle], splits, plan); err != nil {
		return err
	}
	return herdrPlanColumn(panes[middle:], splits, plan)
}

func herdrColumnSplit(bounds Rect, splits []herdrLayoutSplit) (herdrLayoutSplit, error) {
	var match herdrLayoutSplit
	found := false
	for _, split := range splits {
		if !split.down || split.rect != bounds {
			continue
		}
		if found {
			return herdrLayoutSplit{}, herdrErrorf("herdr split tree does not match the live stack")
		}
		match, found = split, true
	}
	if !found {
		return herdrLayoutSplit{}, herdrErrorf("herdr split tree does not match the live stack")
	}
	return match, nil
}

type herdrLayoutSplit struct {
	rect  Rect
	down  bool
	ratio float64
}

func parseHerdrLayoutSplit(raw jsontext.Value) (herdrLayoutSplit, error) {
	fields := callerJSONObject(raw)
	direction, err := herdrString(fields, "pane layout", "direction")
	if err != nil {
		return herdrLayoutSplit{}, err
	}
	if direction != "right" && direction != "down" {
		return herdrLayoutSplit{}, herdrErrorf("unsupported herdr split direction")
	}
	var ratio *float64
	if err := json.Unmarshal(fields["ratio"], &ratio); err != nil || ratio == nil {
		return herdrLayoutSplit{}, herdrErrorf("herdr pane layout missing 'ratio' field")
	}
	if *ratio <= 0 || *ratio > 1 {
		return herdrLayoutSplit{}, herdrErrorf("unsupported herdr split ratio")
	}
	rect, err := herdrRectangle(fields["rect"])
	if err != nil {
		return herdrLayoutSplit{}, err
	}
	return herdrLayoutSplit{rect: rect, down: direction == "down", ratio: *ratio}, nil
}

func herdrRoundRatio(ratio float64) float64 {
	return math.Round(ratio*10000) / 10000
}
