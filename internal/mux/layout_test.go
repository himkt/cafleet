package mux

import (
	"errors"
	"fmt"
	"iter"
	"math"
	"reflect"
	"slices"
	"testing"
)

func TestNewRectRequiresPositiveUint32Geometry(t *testing.T) {
	const max = int64(math.MaxUint32)
	if rect, err := NewRect(max, max, max, max); err != nil || rect.Right() != 2*max || rect.Bottom() != 2*max {
		t.Fatalf("maximal rectangle = %+v, %v; expect edges at %d", rect, err, 2*max)
	}
	for _, tc := range []struct {
		name                string
		x, y, width, height int64
	}{
		{"negative x", -1, 0, 1, 1},
		{"negative y", 0, -1, 1, 1},
		{"zero width", 0, 0, 0, 1},
		{"zero height", 0, 0, 1, 0},
		{"negative width", 0, 0, -1, 1},
		{"oversized x", max + 1, 0, 1, 1},
		{"oversized y", 0, max + 1, 1, 1},
		{"oversized width", 0, 0, max + 1, 1},
		{"oversized height", 0, 0, 1, max + 1},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := NewRect(tc.x, tc.y, tc.width, tc.height)
			layoutTestError(t, err, "invalid pane layout rectangle")
		})
	}
}

func TestWindowLayoutChecksManagedPaneIdentity(t *testing.T) {
	for _, tc := range []struct {
		name          string
		live, managed []string
		shared        bool
		wantError     string
	}{
		{"fully managed in any order", []string{"%1", "%2"}, []string{"%2", "%1"}, false, ""},
		{"unrelated pane", []string{"%1", "%2"}, []string{"%1"}, true, ""},
		{"empty live ID", []string{"%1", ""}, []string{"%1"}, false, "invalid or repeated pane ID in live layout"},
		{"repeated live ID", []string{"%1", "%1"}, []string{"%1"}, false, "invalid or repeated pane ID in live layout"},
		{"repeated managed ID", []string{"%1", "%2"}, []string{"%1", "%1"}, false, "managed pane %1 is recorded more than once"},
		{"missing managed ID", []string{"%1", "%2"}, []string{"%1", "%3"}, false, "managed pane %3 is missing from the expected live window"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var layout WindowLayout
			for _, id := range tc.live {
				layout.Panes = append(layout.Panes, PaneRect{PaneID: id, Rect: Rect{Width: 1, Height: 1}})
			}
			got, err := layout.Shared(tc.managed)
			fullErr := layout.FullyManaged(tc.managed)
			if tc.wantError != "" {
				layoutTestError(t, err, tc.wantError)
				layoutTestError(t, fullErr, tc.wantError)
				return
			}
			if err != nil || got != tc.shared {
				t.Fatalf("Shared = %v, %v; want %v", got, err, tc.shared)
			}
			if tc.shared {
				layoutTestError(t, fullErr, "live window contains unrelated panes")
			} else if fullErr != nil {
				t.Fatal(fullErr)
			}
		})
	}
}

func TestWindowLayoutReturnsOrderedFullHeightStacks(t *testing.T) {
	layout := layoutTestStacks()
	original := slices.Clone(layout.Panes)
	director := "%1"
	got, err := layout.Columns(&director)
	want := [][]PaneRect{{original[2]}, {original[1], original[0]}}
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("columns = %+v, %v; want %+v", got, err, want)
	}
	if !slices.Equal(layout.Panes, original) {
		t.Fatalf("layout panes reordered: %+v; want %+v", layout.Panes, original)
	}
}

func TestWindowLayoutRejectsUnsupportedGeometry(t *testing.T) {
	for _, tc := range []struct {
		name   string
		change func(*WindowLayout)
	}{
		{"no panes", func(l *WindowLayout) { l.Panes = nil }},
		{"wrong column origin", func(l *WindowLayout) { l.Panes[2].Rect.X-- }},
		{"wrong pane gap", func(l *WindowLayout) { l.Panes[0].Rect.Y++ }},
		{"short stack", func(l *WindowLayout) { l.Panes[0].Rect.Height-- }},
		{"short combined width", func(l *WindowLayout) { l.Area.Width++ }},
		{"inconsistent width within stack", func(l *WindowLayout) { l.Panes[0].Rect.Width-- }},
		{"three full-height columns", func(l *WindowLayout) {
			l.Panes = []PaneRect{
				{PaneID: "%1", Rect: Rect{X: 5, Y: 7, Width: 33, Height: 60}},
				{PaneID: "%2", Rect: Rect{X: 39, Y: 7, Width: 33, Height: 60}},
				{PaneID: "%3", Rect: Rect{X: 73, Y: 7, Width: 33, Height: 60}},
			}
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			layout := layoutTestStacks()
			tc.change(&layout)
			_, err := layout.Columns(nil)
			layoutTestError(t, err, "unsupported full-height stack geometry")
		})
	}
	t.Run("Director must be sole left pane", func(t *testing.T) {
		layout := layoutTestStacks()
		layout.Panes[2].Rect.Height = 29
		layout.Panes = append(layout.Panes, PaneRect{PaneID: "%4", Rect: Rect{X: 5, Y: 37, Width: 50, Height: 30}})
		if _, err := layout.Columns(nil); err != nil {
			t.Fatalf("fixture columns with no Director constraint: %v", err)
		}
		director := "%1"
		_, err := layout.Columns(&director)
		layoutTestError(t, err, "Director is not the sole pane of the left column")
	})
}

func TestWindowOccupancySplitUsesColumnBottomOrSingleton(t *testing.T) {
	for _, tc := range []struct {
		name        string
		left, right []string
		side        ColumnSide
		want        ColumnSplit
	}{
		{"opens right of singleton", []string{"%1"}, nil, "right", ColumnSplit{Direction: SplitRightOf, Anchor: "%1"}},
		{"uses bottom of left", []string{"%1", "%2"}, []string{"%3"}, "left", ColumnSplit{Direction: SplitBelow, Anchor: "%2"}},
		{"uses bottom of right", []string{"%1"}, []string{"%3", "%4"}, "right", ColumnSplit{Direction: SplitBelow, Anchor: "%4"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			window := WindowOccupancy{Left: tc.left, Right: tc.right}
			if got, err := window.Split(tc.side); err != nil || got != tc.want {
				t.Fatalf("split = %+v, %v; want %+v", got, err, tc.want)
			}
		})
	}
	for _, tc := range []struct {
		window WindowOccupancy
		side   ColumnSide
	}{
		{WindowOccupancy{}, "left"},
		{WindowOccupancy{Left: []string{"%1", "%2"}}, "right"},
		{WindowOccupancy{Left: []string{"%1"}}, "invalid"},
	} {
		if got, err := tc.window.Split(tc.side); err == nil {
			t.Errorf("accepted invalid split %+v for side %q in %+v", got, tc.side, tc.window)
		}
	}
}

func TestWindowLayoutRevalidatesTheExactSelectedSplit(t *testing.T) {
	layout := WindowLayout{
		Area: Rect{Width: 101, Height: 30}, Gap: 1,
		Panes: []PaneRect{{PaneID: "%1", Rect: Rect{Width: 50, Height: 30}}, {PaneID: "%2", Rect: Rect{X: 51, Width: 50, Height: 30}}},
	}
	director := "%1"
	managed := []string{"%1", "%2"}
	split := ColumnSplit{Direction: SplitBelow, Anchor: "%2"}
	if err := layout.ValidateSplit(managed, &director, split, "tmux"); err != nil {
		t.Fatal(err)
	}
	const stale = "live window no longer admits the selected split"
	layoutTestError(t, layout.ValidateSplit(managed, &director, split, "herdr"), stale)
	layoutTestError(t, layout.ValidateSplit(managed, &director, ColumnSplit{Direction: SplitBelow, Anchor: "%1"}, "tmux"), stale)
	layoutTestError(t, layout.ValidateSplit(managed, &director, ColumnSplit{Direction: SplitRightOf, Anchor: "%2"}, "tmux"), stale)
	layoutTestError(t, layout.ValidateSplit(managed[:1], &director, split, "tmux"), "live window contains unrelated panes")
}

func TestChooseSlotUsesBackendChromeAndStackCap(t *testing.T) {
	for _, tc := range []struct {
		backend string
		height  int64
		count   int
		reuse   bool
	}{
		{"tmux", 29, 1, false}, {"tmux", 30, 1, true},
		{"herdr", 31, 1, false}, {"herdr", 32, 1, true},
		{"tmux", 150, 7, true}, {"tmux", 150, 8, false},
		{"herdr", 150, 7, true}, {"herdr", 150, 8, false},
	} {
		t.Run(fmt.Sprintf("%s/%d rows/%d panes", tc.backend, tc.height, tc.count), func(t *testing.T) {
			right := []string{"a", "b", "c", "d", "e", "f", "g", "h"}
			director := layoutTestWindow(0, tc.height, []string{"director"}, right[:tc.count])
			choice, err := ChooseSlot(3, layoutTestWindows(director), 4, tc.backend)
			if err != nil {
				t.Fatal(err)
			}
			if tc.reuse {
				layoutTestExisting(t, choice, director, "right")
			} else {
				layoutTestNew(t, choice)
			}
		})
	}
}

func TestChooseSlotBalancesOverflowAndSkipsSharedWindows(t *testing.T) {
	director := layoutTestWindow(0, 150, []string{"director"}, nil)
	director.Shared = true
	for _, backend := range []string{"tmux", "herdr"} {
		for _, tc := range []struct {
			name        string
			height      int64
			left, right []string
			side        ColumnSide
		}{
			{"opens right beside a short singleton", 10, []string{"A"}, nil, "right"},
			{"breaks ties to the left", 50, []string{"A"}, []string{"B"}, "left"},
			{"uses the shorter right", 50, []string{"A", "C"}, []string{"B"}, "right"},
			{"uses the shorter left", 50, []string{"A"}, []string{"B", "D"}, "left"},
			{"refills a sole stack", 50, []string{"B", "D"}, nil, "left"},
			{"opens a new window after a full sole stack", 50, []string{"B", "D", "F"}, nil, ""},
		} {
			t.Run(backend+"/"+tc.name, func(t *testing.T) {
				overflow := layoutTestWindow(1, tc.height, tc.left, tc.right)
				choice, err := ChooseSlot(3, layoutTestWindows(director, overflow), 4, backend)
				if err != nil {
					t.Fatal(err)
				}
				if tc.side == "" {
					layoutTestNew(t, choice)
				} else {
					layoutTestExisting(t, choice, overflow, tc.side)
				}
			})
		}
	}
	first := layoutTestWindow(1, 50, []string{"A"}, nil)
	second := layoutTestWindow(3, 50, []string{"B"}, nil)
	choice, err := ChooseSlot(3, layoutTestWindows(director, first, second), 2, "tmux")
	if err != nil {
		t.Fatal(err)
	}
	layoutTestExisting(t, choice, first, "right")
	first.Shared, second.Shared = true, true
	_, err = ChooseSlot(3, layoutTestWindows(director, first, second), 2, "tmux")
	layoutTestError(t, err, "fleet layout observed window ordinal 3 beyond stored ordinal 2")
}

func TestChooseSlotValidatesLaterObservationsAfterFindingFit(t *testing.T) {
	director := layoutTestWindow(0, 50, []string{"director"}, nil)
	overflow := layoutTestWindow(2, 50, []string{"A"}, nil)
	for _, tc := range []struct {
		name    string
		windows []WindowOccupancy
	}{
		{"missing Director", nil},
		{"first ordinal is not zero", []WindowOccupancy{overflow}},
		{"duplicate ordinal", []WindowOccupancy{director, overflow, overflow}},
		{"backwards ordinal", []WindowOccupancy{director, overflow, layoutTestWindow(1, 50, []string{"B"}, nil)}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if choice, err := ChooseSlot(3, layoutTestWindows(tc.windows...), 4, "tmux"); err == nil {
				t.Fatalf("invalid ordinal sequence selected %+v", choice)
			}
		})
	}
	readError := errors.New("later observation failed")
	windows := func(yield func(WindowOccupancy, error) bool) {
		if yield(director, nil) {
			yield(WindowOccupancy{}, readError)
		}
	}
	if choice, err := ChooseSlot(3, windows, 4, "tmux"); !errors.Is(err, readError) {
		t.Fatalf("late observation error returned %+v, %v; want %v", choice, err, readError)
	}
}

func layoutTestStacks() WindowLayout {
	return WindowLayout{
		Area: Rect{X: 5, Y: 7, Width: 101, Height: 60}, Gap: 1,
		Panes: []PaneRect{
			{PaneID: "%3", Rect: Rect{X: 56, Y: 37, Width: 50, Height: 30}},
			{PaneID: "%2", Rect: Rect{X: 56, Y: 7, Width: 50, Height: 29}},
			{PaneID: "%1", Rect: Rect{X: 5, Y: 7, Width: 50, Height: 60}},
		},
	}
}

func layoutTestWindow(ordinal, height int64, left, right []string) WindowOccupancy {
	window := WindowOccupancy{
		Ordinal: ordinal, Height: height, Left: left, Right: right,
		WindowID: fmt.Sprintf("@%d", ordinal), WindowName: fmt.Sprintf("cafleet-3-%d", ordinal),
	}
	if ordinal == 0 {
		director := "director"
		window.DirectorPane = &director
	}
	return window
}

func layoutTestWindows(windows ...WindowOccupancy) iter.Seq2[WindowOccupancy, error] {
	return func(yield func(WindowOccupancy, error) bool) {
		for _, window := range windows {
			if !yield(window, nil) {
				return
			}
		}
	}
}

func layoutTestExisting(t *testing.T, got SlotChoice, want WindowOccupancy, side ColumnSide) {
	t.Helper()
	if got.Window == nil || !reflect.DeepEqual(*got.Window, want) || got.Side != side || got.Ordinal != want.Ordinal || got.WindowName != want.WindowName {
		t.Fatalf("slot = %+v (window %+v); want %q in %+v", got, got.Window, side, want)
	}
}

func layoutTestNew(t *testing.T, got SlotChoice) {
	t.Helper()
	if got.Window != nil || got.Side != "left" || got.Ordinal != 5 || got.WindowName != "cafleet-3-5" {
		t.Fatalf("slot = %+v; want left in new cafleet-3-5", got)
	}
	if name := FleetWindowName(3, got.Ordinal); name != got.WindowName {
		t.Fatalf("FleetWindowName = %q; want %q", name, got.WindowName)
	}
}

func layoutTestError(t *testing.T, err error, want string) {
	t.Helper()
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v; want %q", err, want)
	}
}
