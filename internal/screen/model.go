package screen

import (
	"errors"
	"strings"
	"unicode/utf8"
)

type Model struct {
	primary, alternate grid
	parser             parser
	title              func([]byte)
	style, savedStyle  Cell
	lastChar           rune
	usingAlternate     bool
	bracketedPaste     bool
	hideCursor         bool
	synchronizedOutput bool
}

func New(rows, cols uint16, onTitle func([]byte)) (*Model, error) {
	m := &Model{title: onTitle}
	if err := m.Resize(rows, cols); err != nil {
		return nil, err
	}
	return m, nil
}

func (m *Model) Resize(rows, cols uint16) error {
	if rows == 0 || cols == 0 {
		return errors.New("screen dimensions must be positive")
	}
	width := max(2, int(cols))
	m.primary.resize(int(rows), width, true)
	m.alternate.resize(int(rows), width, false)
	return nil
}

func (m *Model) active() *grid {
	if m.usingAlternate {
		return &m.alternate
	}
	return &m.primary
}

func (m *Model) Snapshot() Snapshot {
	g := m.active()
	frame := Snapshot{
		Rows: uint16(len(g.lines)), Cols: uint16(g.cols),
		CursorRow: uint16(g.cursor.row), CursorCol: uint16(g.cursor.col),
		AlternateScreen: m.usingAlternate, BracketedPaste: m.bracketedPaste,
		HideCursor: m.hideCursor, SynchronizedOutput: m.synchronizedOutput,
		Cells: make([][]Cell, len(g.lines)), Wrapped: make([]bool, len(g.lines)),
	}
	cells := make([]Cell, len(g.lines)*g.cols)
	var contents strings.Builder
	wrapping := false
	for i, row := range g.lines {
		start, end := i*g.cols, (i+1)*g.cols
		frame.Cells[i] = cells[start:end:end]
		copy(frame.Cells[i], row.cells)
		frame.Wrapped[i] = row.wrapped
		written := row.writeContents(&contents)
		if wrapping && !written {
			contents.WriteByte('\n')
		}
		if !row.wrapped {
			contents.WriteByte('\n')
		}
		wrapping = row.wrapped
	}
	frame.Contents = strings.TrimRight(contents.String(), "\n")
	return frame
}

func isASCIIControl(b byte) bool {
	return b < 0x20 || b == 0x7f
}

func (m *Model) FeedObserved(input []byte, observe func(end int, snapshot Snapshot) bool) int {
	if observe == nil {
		for _, b := range input {
			m.parser.advance(m, b)
		}
		return len(input)
	}
	for i, b := range input {
		m.parser.advance(m, b)
		end := i + 1
		boundary := isASCIIControl(b) || end == len(input) || isASCIIControl(input[end])
		if boundary && !observe(end, m.Snapshot()) {
			return end
		}
	}
	return len(input)
}

func (m *Model) saveCursor() {
	g := m.active()
	g.savedCursor, g.savedOrigin = g.cursor, g.origin
	m.savedStyle = m.style
}

func (m *Model) restoreCursor() {
	g := m.active()
	g.cursor, g.origin = g.savedCursor, g.savedOrigin
	m.style = m.savedStyle
}

func (m *Model) reset() {
	rows, cols := len(m.primary.lines), m.primary.cols
	m.primary = newGrid(rows, cols, true)
	m.alternate = newGrid(rows, cols, false)
	m.style, m.savedStyle = Cell{}, Cell{}
	m.lastChar = 0
	m.usingAlternate, m.bracketedPaste, m.hideCursor, m.synchronizedOutput = false, false, false, false
}

func (m *Model) print(r rune) {
	if r == '\ufffd' || r >= 0x80 && r < 0xa0 {
		return
	}
	width := runeColumns(r)
	if width == 0 {
		m.combine(r)
		return
	}
	g := m.active()
	last := g.lines[g.cursor.row].cells[g.cols-1]
	g.wrap(width, last.Contents != "" || last.WideContinuation)
	position := g.cursor
	cell := &g.lines[position.row].cells[position.col]
	wasWide := cell.Wide
	*cell = m.style
	cell.Contents, cell.Wide = string(r), width == 2
	g.cursor.col += width
	m.lastChar = r
	m.repairWide(position, wasWide, width == 2)
}

func (m *Model) combine(r rune) {
	g := m.active()
	position := g.cursor
	if position.col == 0 {
		return
	}
	position.col--
	if position.col > 0 && g.lines[position.row].cells[position.col].WideContinuation {
		position.col--
	}
	cell := &g.lines[position.row].cells[position.col]
	if len(cell.Contents) >= 18 {
		return
	}
	if cell.Contents == "" {
		cell.Contents = " "
	}
	previous, _ := utf8.DecodeLastRuneInString(cell.Contents)
	cell.Contents += string(r)
	wasWide := cell.Wide
	if r == '\ufe0f' && !wasWide && promotesWithVS16(previous) {
		cell.Wide = true
		if g.cursor.col == g.cols {
			g.wrap(1, false)
			// Resolve the original coordinates after scrolling, as vt100 does.
			// A promoted cell can remain at the edge of the row that scrolled up.
			original := &g.lines[position.row].cells[position.col]
			contents := original.Contents
			*original = m.style
			position = g.cursor
			cell = &g.lines[position.row].cells[position.col]
			if contents != "" {
				*cell = m.style
				cell.Contents, cell.Wide = contents, true
			}
			g.cursor.col++
		}
		g.cursor.col++
	}
	m.repairWide(position, wasWide, cell.Wide)
}

func (m *Model) repairWide(position cursor, wasWide, isWide bool) {
	row := &m.active().lines[position.row]
	col := position.col
	if col > 0 && row.cells[col-1].Wide {
		row.cells[col-1].clearText()
	}
	if col+1 == len(row.cells) {
		return
	}
	if wasWide && !isWide {
		row.cells[col+1] = m.style
		row.cells[col+1].Contents = " "
	}
	if !wasWide && isWide {
		nextWasWide := row.cells[col+1].Wide
		row.cells[col+1] = Cell{WideContinuation: true}
		if nextWasWide && col+2 < len(row.cells) {
			row.cells[col+2] = m.style
			if col+2 == len(row.cells)-1 {
				row.wrapped = false
			}
		}
	}
}
