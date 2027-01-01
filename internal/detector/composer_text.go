package detector

import (
	"regexp"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"
)

type ComposerText struct {
	ModePrefix                        *string
	Segments                          []Segment
	clipped, scrolled, explicitScroll bool
	measured                          *measuredText
}

type Segment struct {
	Kind  string
	Items []TextItem
	Count int
}

type TextItem struct {
	Text  string
	Break bool
	join  *rowJoin
}

type rowJoin struct {
	remaining, paintedRemaining, nextCell, word int
	terminalWrap                                bool
}

type measuredText struct {
	visible, collapsed                                                  []Segment
	mode                                                                string
	trailingBlankRows, cursorSuffix                                     int
	paintedSuffix, uncertainSuffix, unprovenWrap, unreadablePlaceholder bool
	notification                                                        bool
}

var pastePlaceholder = regexp.MustCompile(`\[Pasted Content ([0-9]+) chars\]`)

func anchoredEnd(pattern *regexp.Regexp, text string) (int, bool) {
	match := pattern.FindStringIndex(text)
	if match == nil || match[0] != 0 {
		return 0, false
	}
	return match[1], true
}

func ExtractComposerText(backend string, view View) (*ComposerText, error) {
	spec, err := checkedEditor(backend, view)
	if err != nil {
		return nil, err
	}
	match := spec.draftMatch(view)
	if match == nil {
		return nil, nil
	}
	bottom := *match.composerBottom
	top := match.region.top
	rows := make([]string, 0, bottom-top)
	marked := false
	for row := top; row < bottom; row++ {
		text := typedRow(view, row)
		gutter := view.Screen.Cells[row][view.PaintedCols-1]
		canMark := backend != "codex" || gutter.Dim && (gutter.Contents == "↑" || gutter.Contents == "↓")
		if spec.scrollMarker != nil && canMark && spec.scrollMarker.MatchString(text) {
			marked = true
			text = spec.scrollMarker.ReplaceAllString(text, "")
			if text == "" {
				continue
			}
		}
		rows = append(rows, text)
	}
	if backend == "opencode" && len(rows) > 0 {
		rows = rows[1:]
	}
	if len(rows) == 0 {
		return nil, nil
	}
	opening, found := anchoredEnd(spec.firstPrefix, rows[0])
	if !found && marked {
		opening, found = anchoredEnd(spec.continuationPrefix, rows[0])
	}
	if !found {
		return nil, nil
	}
	var joined strings.Builder
	joined.WriteString(rows[0][opening:])
	breaks := make(map[int]TextItem)
	count := 1
	for _, text := range rows[1:] {
		end, ok := anchoredEnd(spec.continuationPrefix, text)
		if !ok {
			break
		}
		breaks[joined.Len()] = TextItem{Break: true}
		joined.WriteString(text[end:])
		count++
	}
	segments, ok := composerSegments(joined.String(), breaks, backend == "codex")
	if !ok {
		return nil, nil
	}
	modePrefix := "!"
	scrolled := marked || backend == "opencode" && count >= min(6, max(0, int(view.Screen.Rows)-3))
	return &ComposerText{ModePrefix: &modePrefix, Segments: segments, clipped: bottom == view.Screen.Rows, scrolled: scrolled, explicitScroll: marked}, nil
}

func appendTextItems(items []TextItem, text string, offset int, breaks map[int]TextItem) []TextItem {
	start := 0
	for i := range text {
		if item, ok := breaks[offset+i]; ok {
			if i > start {
				items = append(items, TextItem{Text: text[start:i]})
			}
			items = append(items, item)
			start = i
		}
	}
	if start < len(text) {
		items = append(items, TextItem{Text: text[start:]})
	}
	return items
}

func composerSegments(text string, breaks map[int]TextItem, placeholders bool) ([]Segment, bool) {
	var segments []Segment
	var items []TextItem
	var offset int
	if placeholders {
		for _, placeholder := range pastePlaceholder.FindAllStringSubmatchIndex(text, -1) {
			start, end := placeholder[0], placeholder[1]
			if strings.Contains(text[offset:start], "[Pasted ") {
				return nil, false
			}
			for i := start + 1; i < end; i++ {
				if item, ok := breaks[i]; ok && item.join != nil && !item.join.terminalWrap && item.join.nextCell <= item.join.remaining {
					return nil, false
				}
			}
			items = appendTextItems(items, text[offset:start], offset, breaks)
			if item, ok := breaks[start]; ok {
				items = append(items, item)
			}
			if len(items) > 0 {
				segments = append(segments, Segment{Kind: "text", Items: items})
				items = nil
			}
			count, err := strconv.Atoi(text[placeholder[2]:placeholder[3]])
			if err != nil || count <= 0 {
				return nil, false
			}
			segments = append(segments, Segment{Kind: "scalars", Count: count})
			offset = end
		}
		if strings.Contains(text[offset:], "[Pasted ") {
			return nil, false
		}
	}
	items = appendTextItems(items, text[offset:], offset, breaks)
	if len(items) > 0 {
		segments = append(segments, Segment{Kind: "text", Items: items})
	}
	return segments, true
}

func claudeCursor(view View, row uint16) (uint16, bool) {
	s := view.Screen
	if !view.CursorKnown || s.CursorRow != row || s.CursorCol >= s.Cols || !s.HideCursor {
		return 0, false
	}
	cell := s.Cells[row][s.CursorCol]
	return s.CursorCol, cell.Contents == " " && styleOf(cell) == (cellStyle{inverse: true})
}

type payloadRow struct {
	text                                                            string
	remaining, paintedRemaining, firstCell, firstWord, cursorSuffix int
	wrapped, paintedSuffix, uncertainSuffix                         bool
	fillsWidth, caretAtStart                                        bool
}

func (r *directorRows) formattedText(backend string, spec editorSpec, edit editorCandidate, scrolled, notification bool) *ComposerText {
	width := int(r.view.PaintedCols) - 4
	if backend == "codex" {
		width++
	}
	paintedWidth := width
	var inset *cellStyle
	if edit.layout == codexBlankInsets && !r.view.CursorKnown {
		width = int(r.view.Screen.Cols) - 3
		inset = r.insetPadding(edit.editable)
	}
	if width <= 0 || paintedWidth <= 0 || backend == "opencode" && edit.editable.top == 0 {
		return nil
	}
	rows := make([]payloadRow, 0, edit.editable.bottom-edit.editable.top)
	for row := edit.editable.top; row < edit.editable.bottom; row++ {
		payload, ok := r.readPayload(backend, spec, row, width, paintedWidth, row == edit.editable.top, scrolled, inset)
		if !ok {
			return nil
		}
		rows = append(rows, payload)
	}
	if notification && backend == "codex" && paintedWidth == width && len(rows) >= 2 {
		previous, last := rows[len(rows)-2], rows[len(rows)-1]
		if previous.fillsWidth && last.text == "" && last.caretAtStart && !last.uncertainSuffix {
			rows = rows[:len(rows)-1]
		}
	}
	var result strings.Builder
	breaks := make(map[int]TextItem)
	trailing := 0
	uncertain := false
	for i, payload := range rows {
		if i > 0 {
			previous := rows[i-1]
			if previous.text == "" || payload.text == "" {
				result.WriteByte('\n')
			} else {
				wrap, wordWidth := previous.wrapped, payload.firstWord
				if backend == "codex" {
					boundary, measuredWidth := codexWordBoundary(previous.text, payload.text, wordWidth,
						previous.remaining, payload.firstCell, notification)
					wordWidth = measuredWidth
					wrap = wrap || boundary && wordWidth > previous.remaining
				} else if backend == "claude" && notification && paintedWidth == width {
					wrap = wrap || payload.firstCell > max(0, previous.remaining-1)
				}
				breaks[result.Len()] = TextItem{Break: true, join: &rowJoin{previous.remaining, previous.paintedRemaining, payload.firstCell, wordWidth, wrap}}
			}
		}
		result.WriteString(payload.text)
		uncertain = uncertain || payload.uncertainSuffix
		if payload.text == "" {
			trailing++
		} else {
			trailing = 0
		}
	}
	joined := result.String()
	unprovenWrap := paintedWidth < width && len(rows) > 1
	opaqueOffset := -1
	if notification && backend == "codex" {
		opaqueOffset = strings.Index(joined, "[Pasted ")
	}
	if notification && !notificationDraftVisible(rows, opaqueOffset, edit.clipped || scrolled, unprovenWrap) {
		return nil
	}
	visible := []Segment{{Kind: "text", Items: appendTextItems(nil, joined, 0, breaks)}}
	collapsed, ok := composerSegments(joined, breaks, backend == "codex")
	mode := "!"
	last := rows[len(rows)-1]
	return &ComposerText{ModePrefix: &mode, clipped: edit.clipped, scrolled: scrolled, measured: &measuredText{
		mode: edit.mode, visible: visible, collapsed: collapsed, trailingBlankRows: min(trailing, len(rows)-1),
		cursorSuffix: last.cursorSuffix, paintedSuffix: last.paintedSuffix, uncertainSuffix: uncertain,
		unprovenWrap: unprovenWrap, unreadablePlaceholder: !ok, notification: notification,
	}}
}

func notificationDraftVisible(rows []payloadRow, opaqueOffset int, clipped, unprovenWrap bool) bool {
	var hasText bool
	offset := 0
	for i, row := range rows {
		if i > 0 {
			previous := rows[i-1]
			if unprovenWrap || previous.text != "" && row.text != "" && !previous.wrapped {
				return false
			}
			if previous.text == "" || row.text == "" {
				offset++
				hasText = true
			}
		}
		visible := row.text
		opaque := opaqueOffset >= offset && opaqueOffset <= offset+len(visible)
		if opaque {
			visible = visible[:opaqueOffset-offset]
		}
		if text := strings.TrimLeftFunc(visible, unicode.IsSpace); text != "" {
			return text[0] != '/' && text[0] != '!'
		}
		if opaque || row.uncertainSuffix {
			return false
		}
		hasText = hasText || visible != ""
		offset += len(row.text)
	}
	last := rows[len(rows)-1]
	return hasText && !clipped && !unprovenWrap && last.paintedRemaining > 0 && !last.wrapped
}

func (r *directorRows) insetPadding(edit regionBounds) *cellStyle {
	if edit.top == 0 || edit.bottom >= r.view.Screen.Rows {
		return nil
	}
	style := styleOf(r.cell(edit.top-1, 0))
	if style.inverse {
		return nil
	}
	for _, row := range []uint16{edit.top - 1, edit.bottom} {
		for _, cell := range r.view.Screen.Cells[row][:r.view.PaintedCols] {
			if cell.Contents != " " || styleOf(cell) != style {
				return nil
			}
		}
	}
	return &style
}

func (r *directorRows) readPayload(backend string, spec editorSpec, row uint16, width, paintedWidth int, first, scrolled bool, inset *cellStyle) (payloadRow, bool) {
	cells := r.view.Screen.Cells[row][:r.view.PaintedCols]
	gutter := r.scrollArrow(row) != ""
	var painted strings.Builder
	type boundary struct{ byteEnd, column int }
	boundaries := []boundary{{0, 0}}
	for col, cell := range cells {
		if cell.WideContinuation {
			continue
		}
		painted.WriteString(cellText(cell))
		end := col + 1
		if cell.Wide {
			end++
		}
		boundaries = append(boundaries, boundary{painted.Len(), end})
	}
	line := painted.String()
	if gutter && spec.scrollMarker != nil {
		if match := spec.scrollMarker.FindStringIndex(line); match != nil && match[1] == len(line) {
			line = line[:match[0]]
		}
	}
	prefix := spec.continuationPrefix
	if first {
		prefix = spec.firstPrefix
	}
	start, ok := anchoredEnd(prefix, line)
	if !ok && first && scrolled {
		start, ok = anchoredEnd(spec.continuationPrefix, line)
	}
	if !ok {
		return payloadRow{}, false
	}
	content := strings.TrimRight(line[start:], " ")
	boundaryIndex := func(byteEnd int) int {
		for i, position := range boundaries {
			if position.byteEnd >= byteEnd {
				return i
			}
		}
		panic("editor byte offset exceeds row")
	}
	column := func(byteEnd int) int { return boundaries[boundaryIndex(byteEnd)].column }
	payloadStart := column(start)
	renderedEnd := column(start + len(content))
	word := strings.TrimLeft(content, " ")
	wordStart := start + len(content) - len(word)
	word, _, _ = strings.Cut(word, " ")
	firstCell := 1
	if content != "" {
		i := boundaryIndex(start)
		firstCell = 0
		if boundaries[i].byteEnd == start {
			firstCell = boundaries[i+1].column - payloadStart
		}
	}
	paintedEnd := len(cells)
	if gutter {
		paintedEnd--
	}
	end := min(payloadStart+width, paintedEnd)
	padding := inset
	for col := paintedEnd - 1; col >= renderedEnd; col-- {
		cell := cells[col]
		if !cell.WideContinuation && (cell.Contents == "" || col >= end && cell.Contents == " " && !cell.Inverse) {
			style := styleOf(cell)
			padding = &style
			break
		}
	}
	blockCol, block := claudeCursor(r.view, row)
	isCursor := func(col int) bool { return backend == "claude" && block && col == int(blockCol) }
	styledEnd := renderedEnd
	for col := end - 1; col >= renderedEnd; col-- {
		cell := cells[col]
		if cell.Contents == " " && !isCursor(col) && (cell.Inverse || padding != nil && styleOf(cell) != *padding) {
			styledEnd = col + 1
			break
		}
	}
	cursorEnd := renderedEnd
	cursorCol := int(r.view.Screen.CursorCol)
	if r.view.CursorKnown && r.view.Screen.CursorRow == row && cursorCol >= renderedEnd && cursorCol <= end {
		cursorEnd = cursorCol
	}
	provenEnd := max(styledEnd, cursorEnd)
	uncertain := false
	if padding == nil {
		for col := provenEnd; col < end; col++ {
			cell := cells[col]
			uncertain = uncertain || cell.Contents == " " && !isCursor(col) && styleOf(cell) != (cellStyle{})
		}
	}
	return payloadRow{
		text: content + strings.Repeat(" ", provenEnd-renderedEnd), remaining: max(0, payloadStart+width-provenEnd),
		paintedRemaining: max(0, payloadStart+paintedWidth-provenEnd), firstCell: firstCell,
		firstWord: column(wordStart+len(word)) - column(wordStart), cursorSuffix: max(0, cursorEnd-styledEnd),
		wrapped: r.view.Screen.Wrapped[row], paintedSuffix: styledEnd > renderedEnd, uncertainSuffix: uncertain,
		fillsWidth:   renderedEnd == payloadStart+width,
		caretAtStart: r.view.CursorKnown && r.view.Screen.CursorRow == row && cursorCol == payloadStart,
	}, true
}

func (text *ComposerText) Compare(chunks []string) string {
	literal := []rune(strings.Join(chunks, ""))
	prefix := 0
	if text.ModePrefix != nil && strings.HasPrefix(string(literal), *text.ModePrefix) {
		prefix = utf8.RuneCountInString(*text.ModePrefix)
	}
	if text.measured != nil {
		if text.measured.mode == chatMode {
			prefix = 0
		} else if prefix == 0 {
			return "contradicts"
		}
		return text.compareMeasured(chunks, literal, prefix)
	}
	for _, start := range []int{0, prefix} {
		if !text.explicitScroll && endsAfter(text.Segments, chunks, literal, start, 0, false, false)[len(literal)] {
			return "complete"
		}
	}
	if text.clipped || text.scrolled {
		for _, start := range []int{0, prefix} {
			if len(endsAfter(text.Segments, chunks, literal, start, 0, text.scrolled, false)) > 0 {
				return "partial"
			}
		}
	}
	return "contradicts"
}

func (text *ComposerText) compareMeasured(chunks []string, literal []rune, start int) string {
	m := text.measured
	complete := func(segments []Segment, input []rune, trailing int, unproven bool) bool {
		return segments != nil && start <= len(input) && endsAfter(segments, chunks, input, start, trailing, false, unproven)[len(input)]
	}
	partial := func(segments []Segment, unproven bool) bool {
		return len(segments) > 0 && !(len(segments) == 1 && segments[0].Kind == "text" && len(segments[0].Items) == 0) &&
			len(endsAfter(segments, chunks, literal, start, 0, text.scrolled, unproven)) > 0
	}
	if text.clipped || text.scrolled {
		if partial(m.visible, false) || partial(m.collapsed, false) {
			return "partial"
		}
		if m.notification || m.unreadablePlaceholder || m.unprovenWrap && (partial(m.visible, true) || partial(m.collapsed, true)) {
			return "unreadable"
		}
		return "contradicts"
	}
	if m.notification && (m.uncertainSuffix || m.unprovenWrap) {
		return "unreadable"
	}
	for _, segments := range [][]Segment{m.visible, m.collapsed} {
		if complete(segments, literal, 0, false) {
			if m.uncertainSuffix {
				return "unreadable"
			}
			return "complete"
		}
		if m.trailingBlankRows > 0 && complete(segments, literal, m.trailingBlankRows, false) {
			return "trailing_newline"
		}
		if m.unprovenWrap && (complete(segments, literal, 0, true) || m.trailingBlankRows > 0 && complete(segments, literal, m.trailingBlankRows, true)) {
			return "unreadable"
		}
	}
	if m.notification && (partial(m.visible, false) || partial(m.collapsed, false)) {
		return "partial"
	}
	plain := len(literal)
	for plain > 0 && literal[plain-1] == ' ' {
		plain--
	}
	if m.unreadablePlaceholder || m.notification && m.trailingBlankRows > 0 || !m.paintedSuffix && plain < len(literal) && complete(m.visible, literal[:plain], m.cursorSuffix, false) {
		return "unreadable"
	}
	return "contradicts"
}

func endsAfter(segments []Segment, chunks []string, literal []rune, start, trailing int, anyOffset, unproven bool) map[int]bool {
	positions := map[int]bool{start: true}
	if anyOffset {
		for i := start + 1; i <= len(literal); i++ {
			positions[i] = true
		}
	}
	for i, segment := range segments {
		switch segment.Kind {
		case "text":
			items := segment.Items
			if i+1 == len(segments) && trailing > 0 {
				items = append([]TextItem(nil), items...)
				for trailing > 0 && len(items) > 0 {
					last := &items[len(items)-1]
					if last.Break {
						trailing--
						items = items[:len(items)-1]
						continue
					}
					runes := []rune(last.Text)
					cut := min(trailing, len(runes))
					trailing -= cut
					if cut == len(runes) {
						items = items[:len(items)-1]
					} else {
						last.Text = string(runes[:len(runes)-cut])
					}
				}
				if trailing > 0 {
					return nil
				}
			}
			for _, item := range items {
				positions = advanceText(positions, literal, item, unproven)
				if len(positions) == 0 {
					return nil
				}
			}
		case "scalars":
			next := make(map[int]bool)
			for pos := range positions {
				if segment.Count <= len(literal)-pos {
					next[pos+segment.Count] = true
				}
			}
			positions = next
		case "lines":
			next := make(map[int]bool)
			offset := 0
			for _, chunk := range chunks {
				end := offset + utf8.RuneCountInString(chunk)
				if positions[offset] && strings.Count(chunk, "\n")+1 == segment.Count {
					next[end] = true
				}
				offset = end
			}
			positions = next
		default:
			panic("invalid composer text segment")
		}
	}
	return positions
}

func advanceText(positions map[int]bool, literal []rune, item TextItem, unproven bool) map[int]bool {
	next := make(map[int]bool)
	if !item.Break {
		wanted := []rune(item.Text)
		for pos := range positions {
			if len(wanted) <= len(literal)-pos && string(literal[pos:pos+len(wanted)]) == item.Text {
				next[pos+len(wanted)] = true
			}
		}
		return next
	}
	for pos := range positions {
		if item.join == nil {
			next[pos] = true
			for at := pos; at < len(literal) && literal[at] == ' '; at++ {
				next[at+1] = true
			}
			continue
		}
		join := item.join
		remaining := join.remaining
		if unproven {
			remaining = join.paintedRemaining
		}
		if pos < len(literal) && literal[pos] == '\n' {
			next[pos+1] = true
		}
		if join.terminalWrap || join.nextCell > remaining {
			next[pos] = true
		}
		for at := pos; at < len(literal) && literal[at] == ' ' && at-pos <= remaining; at++ {
			if join.word+at-pos+1 > remaining {
				next[at+1] = true
			}
		}
	}
	return next
}
