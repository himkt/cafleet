package mux

import (
	"cmp"
	"errors"
	"fmt"
	"iter"
	"math"
	"slices"

	"github.com/himkt/cafleet/internal/broker"
)

type ColumnSide = broker.ColumnSide

const (
	minEditorRows = 14
	maxStackPanes = 8
)

var errStackGeometry = errors.New("unsupported full-height stack geometry")

type Rect struct{ X, Y, Width, Height int64 }

func NewRect(x, y, width, height int64) (Rect, error) {
	r := Rect{X: x, Y: y, Width: width, Height: height}
	if !r.valid() {
		return Rect{}, errors.New("invalid pane layout rectangle")
	}
	return r, nil
}

func (r Rect) valid() bool {
	return r.X >= 0 && r.X <= math.MaxUint32 && r.Y >= 0 && r.Y <= math.MaxUint32 &&
		r.Width > 0 && r.Width <= math.MaxUint32 && r.Height > 0 && r.Height <= math.MaxUint32
}

func (r Rect) Right() int64  { return r.X + r.Width }
func (r Rect) Bottom() int64 { return r.Y + r.Height }

type PaneRect struct {
	PaneID string
	Rect   Rect
}

type WindowLayout struct {
	Area  Rect
	Panes []PaneRect
	Gap   int64
}

func (layout WindowLayout) Shared(managed []string) (bool, error) {
	live := make(map[string]bool, len(layout.Panes))
	for _, pane := range layout.Panes {
		if pane.PaneID == "" || live[pane.PaneID] {
			return false, errors.New("invalid or repeated pane ID in live layout")
		}
		live[pane.PaneID] = true
	}
	expected := make(map[string]bool, len(managed))
	for _, pane := range managed {
		if expected[pane] {
			return false, fmt.Errorf("managed pane %s is recorded more than once", pane)
		}
		if !live[pane] {
			return false, fmt.Errorf("managed pane %s is missing from the expected live window", pane)
		}
		expected[pane] = true
	}
	return len(live) > len(managed), nil
}

func (layout WindowLayout) FullyManaged(managed []string) error {
	shared, err := layout.Shared(managed)
	if err != nil {
		return err
	}
	if shared {
		return errors.New("live window contains unrelated panes")
	}
	return nil
}

func (layout WindowLayout) Columns(directorPane *string) ([][]PaneRect, error) {
	if !layout.Area.valid() || layout.Gap < 0 || len(layout.Panes) == 0 {
		return nil, errStackGeometry
	}
	panes := slices.Clone(layout.Panes)
	slices.SortFunc(panes, func(a, b PaneRect) int {
		return cmp.Or(cmp.Compare(a.Rect.X, b.Rect.X), cmp.Compare(a.Rect.Width, b.Rect.Width), cmp.Compare(a.Rect.Y, b.Rect.Y))
	})
	columns := make([][]PaneRect, 0, 2)
	for len(panes) != 0 {
		first := panes[0].Rect
		end := len(panes)
		for i, pane := range panes {
			if pane.Rect.X != first.X || pane.Rect.Width != first.Width {
				end = i
				break
			}
		}
		column := panes[:end:end]
		if len(columns) == 2 || !layout.fullHeight(column) {
			return nil, errStackGeometry
		}
		columns = append(columns, column)
		panes = panes[end:]
	}
	left := columns[0][0].Rect
	right := columns[len(columns)-1][0].Rect
	if left.X != layout.Area.X || right.Right() != layout.Area.Right() ||
		len(columns) == 2 && right.X-left.Right() != layout.Gap {
		return nil, errStackGeometry
	}
	if directorPane != nil && (len(columns[0]) != 1 || columns[0][0].PaneID != *directorPane) {
		return nil, errors.New("Director is not the sole pane of the left column")
	}
	return columns, nil
}

func (layout WindowLayout) fullHeight(column []PaneRect) bool {
	if column[0].Rect.Y != layout.Area.Y {
		return false
	}
	for i, pane := range column {
		if !pane.Rect.valid() || i > 0 && pane.Rect.Y-column[i-1].Rect.Bottom() != layout.Gap {
			return false
		}
	}
	return column[len(column)-1].Rect.Bottom() == layout.Area.Bottom()
}

func (layout WindowLayout) ValidateSplit(managed []string, directorPane *string, split ColumnSplit, backend string) error {
	if err := layout.FullyManaged(managed); err != nil {
		return err
	}
	columns, err := layout.Columns(directorPane)
	if err != nil {
		return err
	}
	slotRows, err := paneSlotRows(backend)
	if err != nil {
		return err
	}
	window := WindowOccupancy{Height: layout.Area.Height, Left: columnIDs(columns[0])}
	if len(columns) == 2 {
		window.Right = columnIDs(columns[1])
	}
	if side, ok := window.eligibleSide(directorPane != nil, slotRows); ok {
		expected, err := window.Split(side)
		if err != nil {
			return err
		}
		if expected == split {
			return nil
		}
	}
	return errors.New("live window no longer admits the selected split")
}

func columnIDs(column []PaneRect) []string {
	ids := make([]string, len(column))
	for i, pane := range column {
		ids[i] = pane.PaneID
	}
	return ids
}

type WindowOccupancy struct {
	Ordinal, Height      int64
	WindowID, WindowName string
	Left, Right          []string
	DirectorPane         *string
	Shared               bool
}

func (window WindowOccupancy) Split(side ColumnSide) (ColumnSplit, error) {
	var stack []string
	switch side {
	case "left":
		stack = window.Left
	case "right":
		stack = window.Right
		if len(stack) == 0 {
			if len(window.Left) != 1 || window.Left[0] == "" {
				return ColumnSplit{}, errors.New("opening a right column requires a sole left pane")
			}
			return ColumnSplit{Direction: SplitRightOf, Anchor: window.Left[0]}, nil
		}
	default:
		return ColumnSplit{}, fmt.Errorf("invalid column side %q", side)
	}
	if len(stack) == 0 || stack[len(stack)-1] == "" {
		return ColumnSplit{}, fmt.Errorf("%s column requires a live bottom pane", side)
	}
	return ColumnSplit{Direction: SplitBelow, Anchor: stack[len(stack)-1]}, nil
}

func paneSlotRows(backend string) (int64, error) {
	switch backend {
	case "tmux":
		return minEditorRows + 1, nil
	case "herdr":
		return minEditorRows + 2, nil
	default:
		return 0, fmt.Errorf("unknown multiplexer backend: %s", backend)
	}
}

func (window WindowOccupancy) eligibleSide(director bool, slotRows int64) (ColumnSide, bool) {
	left, right := len(window.Left), len(window.Right)
	fits := func(occupants int) bool {
		return occupants < maxStackPanes && int64(occupants+1)*slotRows <= window.Height
	}
	if director {
		return "right", fits(right)
	}
	if left == 1 && right == 0 {
		return "right", true
	}
	rightFits := right > 0 && fits(right)
	if left > 0 && fits(left) && (!rightFits || left <= right) {
		return "left", true
	}
	return "right", rightFits
}

type SlotChoice struct {
	Window     *WindowOccupancy
	Side       ColumnSide
	Ordinal    int64
	WindowName string
}

func ChooseSlot(fleetID int64, windows iter.Seq2[WindowOccupancy, error], lastWindowOrdinal int64, backend string) (SlotChoice, error) {
	slotRows, err := paneSlotRows(backend)
	if err != nil {
		return SlotChoice{}, err
	}
	if windows == nil {
		return SlotChoice{}, errors.New("fleet layout is missing its Director window")
	}
	var choice SlotChoice
	var previous int64
	observed := false
	for window, err := range windows {
		if err != nil {
			return SlotChoice{}, err
		}
		if !observed && window.Ordinal != 0 || observed && window.Ordinal <= previous {
			return SlotChoice{}, fmt.Errorf("fleet layout encountered an invalid window ordinal %d", window.Ordinal)
		}
		previous, observed = window.Ordinal, true
		if choice.Window != nil || window.Shared {
			continue
		}
		if side, ok := window.eligibleSide(window.Ordinal == 0, slotRows); ok {
			window.Left, window.Right = slices.Clone(window.Left), slices.Clone(window.Right)
			if window.DirectorPane != nil {
				director := *window.DirectorPane
				window.DirectorPane = &director
			}
			choice = SlotChoice{Window: &window, Side: side, Ordinal: window.Ordinal, WindowName: window.WindowName}
		}
	}
	if !observed {
		return SlotChoice{}, errors.New("fleet layout is missing its Director window")
	}
	if choice.Window != nil {
		return choice, nil
	}
	if lastWindowOrdinal < 0 || lastWindowOrdinal == math.MaxInt64 {
		return SlotChoice{}, fmt.Errorf("invalid last fleet window ordinal %d", lastWindowOrdinal)
	}
	if lastWindowOrdinal < previous {
		return SlotChoice{}, fmt.Errorf("fleet layout observed window ordinal %d beyond stored ordinal %d", previous, lastWindowOrdinal)
	}
	ordinal := lastWindowOrdinal + 1
	return SlotChoice{Side: "left", Ordinal: ordinal, WindowName: FleetWindowName(fleetID, ordinal)}, nil
}

func FleetWindowName(fleetID, ordinal int64) string {
	return fmt.Sprintf("cafleet-%d-%d", fleetID, ordinal)
}
