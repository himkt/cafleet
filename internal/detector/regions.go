package detector

import (
	"regexp"
	"strings"
	"unicode"

	"github.com/himkt/cafleet/internal/screen"
)

type regionBounds struct{ top, bottom uint16 }

func (r regionBounds) contains(row uint16) bool { return r.top <= row && row < r.bottom }

type cellPosition struct{ row, col uint16 }

type screenSelector uint8

const (
	eitherScreen screenSelector = iota
	primaryScreen
	alternateScreen
)

type cursorRule uint8

const (
	cursorAny cursorRule = iota
	cursorInsideRegion
	cursorAtEnd
	cursorAfterPrompt
)

type bounds struct {
	screen     screenSelector
	start, end *regexp.Regexp
	maxRows    uint16
	cursor     cursorRule
}

type logicalLine struct {
	text string
	regionBounds
	boundaries []cellPosition
}

type screenLines struct {
	view  View
	lines []logicalLine
}

func panelClips(view View, separator rune) map[uint16]uint16 {
	if separator == 0 || view.Screen.Cols < 42 {
		return nil
	}
	clips := make(map[uint16]uint16)
	var divider uint16
	for row, cells := range view.Screen.Cells {
		for col := 40; col < len(cells)-1; col++ {
			cell := cells[col]
			if cell.Contents != string(separator) || cell.Background == cells[col-1].Background || cell.Background != cells[col+1].Background {
				continue
			}
			if divider != 0 && int(divider) != col {
				return nil
			}
			divider = uint16(col)
			clips[uint16(row)] = divider
			break
		}
	}
	return clips
}

func newScreenLines(view View, separator rune) *screenLines {
	clips := panelClips(view, separator)
	result := &screenLines{view: view}
	var text strings.Builder
	var current logicalLine
	for index, cells := range view.Screen.Cells {
		row := uint16(index)
		if current.boundaries == nil {
			current = logicalLine{regionBounds: regionBounds{top: row}, boundaries: []cellPosition{{row: row}}}
		}
		current.bottom = row + 1
		clip, clipped := clips[row]
		if clipped {
			cells = cells[:clip]
		}
		for len(cells) > 0 && cells[len(cells)-1].Contents == "" && !cells[len(cells)-1].WideContinuation {
			cells = cells[:len(cells)-1]
		}
		for col, cell := range cells {
			if cell.WideContinuation {
				continue
			}
			contents := cellText(cell)
			at := cellPosition{row, uint16(col)}
			current.boundaries[len(current.boundaries)-1] = at
			text.WriteString(contents)
			for range len(contents) {
				current.boundaries = append(current.boundaries, at)
			}
			at.col++
			if cell.Wide {
				at.col++
			}
			current.boundaries[len(current.boundaries)-1] = at
		}
		if clipped || !view.Screen.Wrapped[index] || row+1 == view.Screen.Rows {
			current.text = text.String()
			result.lines = append(result.lines, current)
			current = logicalLine{}
			text.Reset()
		}
	}
	return result
}

func (lines *screenLines) contains(pattern *regexp.Regexp) bool {
	for _, line := range lines.lines {
		if pattern.MatchString(line.text) {
			return true
		}
	}
	return false
}

func cursorFree(view View) bool { return !view.CursorKnown || !view.AlternateScreenKnown }

func (s screenSelector) accepts(view View) bool {
	return !view.AlternateScreenKnown || s == eitherScreen || (s == alternateScreen) == view.Screen.AlternateScreen
}

func (lines *screenLines) form(rule bounds, read func(formRegion) *nativeMatch) *nativeMatch {
	regions := lines.candidates(rule, false, nil)
	if !cursorFree(lines.view) && len(regions) != 1 {
		return nil
	}
	var match *nativeMatch
	for _, region := range regions {
		if found := read(region); found != nil {
			if match != nil {
				return nil
			}
			match = found
		}
	}
	return match
}

func (lines *screenLines) composer(rule bounds, read func(formRegion) *nativeMatch) *nativeMatch {
	regions := lines.candidates(rule, true, nil)
	for i := len(regions) - 1; i >= 0; i-- {
		if found := read(regions[i]); found != nil {
			return found
		}
	}
	return nil
}

func (lines *screenLines) candidates(rule bounds, draft bool, suggestion func(screen.Cell) bool) []formRegion {
	view := lines.view
	free := cursorFree(view)
	if !free && !rule.screen.accepts(view) {
		return nil
	}
	cursor := cellPosition{view.Screen.CursorRow, view.Screen.CursorCol}
	var regions []formRegion
	for start, first := range lines.lines {
		starts := rule.start.FindAllStringIndex(first.text, 2)
		if len(starts) != 1 {
			continue
		}
		after := first.boundaries[starts[0][1]]
		if suggestion != nil && !suggestionOnly(view, after.row, after.col, suggestion) {
			continue
		}
		firstEnd := start
		if draft {
			firstEnd++
		}
		closed := false
		for end := firstEnd; end < len(lines.lines); end++ {
			last := lines.lines[end]
			region := regionBounds{first.top, last.bottom}
			if region.bottom-region.top > rule.maxRows {
				closed = true
				break
			}
			ends := rule.end.FindAllStringIndex(last.text, 2)
			if len(ends) != 1 {
				continue
			}
			closed = true
			atEnd := last.boundaries[ends[0][1]]
			if free || rule.cursor == cursorAny || rule.cursor == cursorInsideRegion && region.contains(cursor.row) ||
				rule.cursor == cursorAtEnd && atEnd == cursor || rule.cursor == cursorAfterPrompt && after == cursor {
				regions = append(regions, formRegion{region, lines.lines[start : end+1]})
			}
			if draft {
				break
			}
		}
		region := regionBounds{first.top, view.Screen.Rows}
		if draft && !closed && (free || rule.cursor == cursorAny || rule.cursor == cursorInsideRegion && region.contains(cursor.row)) {
			regions = append(regions, formRegion{region, lines.lines[start:]})
		}
	}
	return regions
}

type formRegion struct {
	bounds regionBounds
	lines  []logicalLine
}

func (r formRegion) text() string {
	var result strings.Builder
	for i, line := range r.lines {
		if i > 0 {
			result.WriteByte('\n')
		}
		result.WriteString(line.text)
	}
	return result.String()
}

type regexMatch struct {
	text    string
	pattern *regexp.Regexp
	indices []int
}

func regionCapture(pattern *regexp.Regexp, text string) *regexMatch {
	matches := pattern.FindAllStringSubmatchIndex(text, 2)
	if len(matches) != 1 {
		return nil
	}
	return &regexMatch{text, pattern, matches[0]}
}

func (m *regexMatch) group(name string) (int, int, bool) {
	if m == nil {
		return 0, 0, false
	}
	i := m.pattern.SubexpIndex(name)
	if i <= 0 || m.indices[2*i] < 0 {
		return 0, 0, false
	}
	return m.indices[2*i], m.indices[2*i+1], true
}

func (m *regexMatch) capture(name string) (string, bool) {
	start, end, ok := m.group(name)
	if !ok {
		return "", false
	}
	return m.text[start:end], true
}

type lineMatch struct {
	index int
	line  logicalLine
	match *regexMatch
}

func (r formRegion) line(pattern *regexp.Regexp) *lineMatch {
	var found *lineMatch
	for i, line := range r.lines {
		matches := pattern.FindAllStringSubmatchIndex(line.text, 2)
		if len(matches) == 0 {
			continue
		}
		if len(matches) != 1 || found != nil {
			return nil
		}
		found = &lineMatch{i, line, &regexMatch{line.text, pattern, matches[0]}}
	}
	return found
}

func (m *lineMatch) capture(name string) (string, bool) {
	if m == nil {
		return "", false
	}
	return m.match.capture(name)
}

func (m *lineMatch) choice(id string) (nativeChoice, bool) {
	if m == nil {
		return nativeChoice{}, false
	}
	start, end, ok := m.match.group("label")
	if !ok || start == end {
		return nativeChoice{}, false
	}
	choice := nativeChoice{id: id, label: m.match.text[start:end], line: m.index}
	for _, position := range m.line.boundaries[start:end] {
		if len(choice.cells) == 0 || choice.cells[len(choice.cells)-1] != position {
			choice.cells = append(choice.cells, position)
		}
	}
	return choice, true
}

func (m *lineMatch) focus(style focusStyle) *nativeFocus {
	if m == nil {
		return nil
	}
	return &nativeFocus{m.index, style}
}

func displayedOperation(value, margin string, continuationOnly bool, trailer string) (string, bool) {
	rows := strings.Split(value, "\n")
	for i, row := range rows {
		if trailer != "" {
			row = strings.TrimSuffix(strings.TrimRightFunc(row, unicode.IsSpace), trailer)
		}
		if !continuationOnly || i > 0 {
			var ok bool
			row, ok = strings.CutPrefix(row, margin)
			if !ok {
				return "", false
			}
		}
		rows[i] = strings.TrimRightFunc(row, unicode.IsSpace)
	}
	return strings.Join(rows, "\n"), true
}
