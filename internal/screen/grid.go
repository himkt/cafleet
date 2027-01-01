package screen

import (
	"slices"
	"strings"
)

type cursor struct{ row, col int }

type line struct {
	cells   []Cell
	wrapped bool
}

type grid struct {
	lines               []line
	cols                int
	cursor, savedCursor cursor
	top, bottom         int
	origin, savedOrigin bool
	scrollback          bool
	rowsScrolled        int
}

func newGrid(rows, cols int, scrollback bool) grid {
	g := grid{cols: cols, bottom: rows - 1, scrollback: scrollback}
	g.lines = make([]line, rows)
	for i := range g.lines {
		g.lines[i].cells = make([]Cell, cols)
	}
	return g
}

func (g *grid) resize(rows, cols int, scrollback bool) {
	oldRows := len(g.lines)
	if oldRows == 0 {
		*g = newGrid(rows, cols, scrollback)
		return
	}
	if oldRows == rows && g.cols == cols {
		return
	}
	g.top, g.bottom = 0, oldRows-1
	if rows < oldRows {
		pushed := max(0, g.cursor.row+1-rows)
		g.scrollUp(pushed)
		clear(g.lines[rows:])
		g.lines = g.lines[:rows:rows]
		g.cursor.row -= pushed
		g.savedCursor.row = min(rows-1, max(0, g.savedCursor.row-pushed))
	} else if rows > oldRows {
		pulled := min(rows-oldRows, g.rowsScrolled)
		g.lines = append(g.lines, make([]line, rows-oldRows)...)
		copy(g.lines[pulled:], g.lines[:oldRows])
		clear(g.lines[:pulled])
		g.rowsScrolled -= pulled
		g.cursor.row += pulled
		g.savedCursor.row += pulled
	}
	g.lines[rows-1].wrapped = false
	for i := range g.lines {
		r := &g.lines[i]
		switch {
		case len(r.cells) < cols:
			r.cells = append(r.cells, make([]Cell, cols-len(r.cells))...)
			r.wrapped = false
		case len(r.cells) > cols:
			clear(r.cells[cols:])
			r.cells = r.cells[:cols]
			r.truncate()
		}
	}
	g.cols, g.bottom = cols, rows-1
	g.cursor.col = min(g.cursor.col, cols-1)
	g.savedCursor.col = min(g.savedCursor.col, cols-1)
}

func (r *line) writeContents(out *strings.Builder) bool {
	end := 0
	for col := 0; col < len(r.cells); col++ {
		cell := r.cells[col]
		if cell.Contents != "" {
			for end < col {
				out.WriteByte(' ')
				end++
			}
			out.WriteString(cell.Contents)
			end = col + 1
			if cell.Wide {
				end++
			}
		}
		if cell.Wide {
			col++
		}
	}
	return end > 0
}

func (c *Cell) clearText() {
	c.Contents, c.Wide, c.WideContinuation = "", false, false
}

func (r *line) clearWidePartner(col int) {
	switch cell := r.cells[col]; {
	case cell.Wide:
		r.cells[min(col+1, len(r.cells)-1)].clearText()
	case cell.WideContinuation && col > 0:
		r.cells[col-1].clearText()
	}
}

func (r *line) truncate() {
	r.wrapped = false
	if last := &r.cells[len(r.cells)-1]; last.Wide {
		last.clearText()
	}
}

func (r *line) erase(start, end int, style Cell) {
	for col := start; col < end; col++ {
		wasWide := r.cells[col].Wide
		r.clearWidePartner(col)
		r.cells[col] = style
		if col == len(r.cells)-1 || wasWide && col == len(r.cells)-2 {
			r.wrapped = false
		}
	}
}

func (r *line) clear(style Cell) {
	for i := range r.cells {
		r.cells[i] = style
	}
	r.wrapped = false
}

func (r *line) insert(col, count int) {
	cells := r.cells[col:]
	count = min(count, len(cells))
	if count == 0 {
		r.wrapped = false
		return
	}
	cutWide := cells[0].WideContinuation
	cells[0].WideContinuation = false
	copy(cells[count:], cells)
	clear(cells[:count])
	cells[0].WideContinuation = cutWide
	r.truncate()
}

func (r *line) delete(col, count int) {
	r.wrapped = false
	end := min(col+count, len(r.cells))
	if col == end {
		return
	}
	r.clearWidePartner(col)
	if end-1 != col {
		r.clearWidePartner(end - 1)
	}
	copy(r.cells[col:], r.cells[end:])
	clear(r.cells[len(r.cells)-(end-col):])
}

func (g *grid) scrollUp(count int) {
	count = min(count, g.bottom-g.top+1)
	if g.scrollback && g.top == 0 {
		g.rowsScrolled += count
	}
	shiftRows(g.lines[g.top:g.bottom+1], count, false)
}

func shiftRows(rows []line, count int, down bool) {
	count = min(count, len(rows))
	if count == 0 {
		return
	}
	split := count
	if down {
		split = len(rows) - count
	}
	slices.Reverse(rows[:split])
	slices.Reverse(rows[split:])
	slices.Reverse(rows)
	inserted := rows[len(rows)-count:]
	if down {
		inserted = rows[:count]
		rows[len(rows)-1].wrapped = false
	}
	for i := range inserted {
		inserted[i].clear(Cell{})
	}
}

func (g *grid) inRegion() bool {
	return g.cursor.row >= g.top && g.cursor.row <= g.bottom
}

func (g *grid) moveRow(delta int, scroll bool) int {
	top, bottom := 0, len(g.lines)-1
	inRegion := g.inRegion()
	if inRegion {
		top, bottom = g.top, g.bottom
	}
	requested := g.cursor.row + delta
	g.cursor.row = min(bottom, max(top, requested))
	if scroll && requested < top {
		shiftRows(g.lines[g.top:g.bottom+1], top-requested, true)
	}
	if scroll && inRegion && requested > bottom {
		count := requested - bottom
		g.scrollUp(count)
		return count
	}
	return 0
}

func (g *grid) wrap(width int, mark bool) {
	if g.cursor.col+width <= g.cols {
		return
	}
	previous := g.cursor.row
	g.cursor.col = 0
	previous -= g.moveRow(1, true)
	if previous >= 0 {
		g.lines[previous].wrapped = mark && previous+1 == g.cursor.row
	}
}

func (g *grid) place(row, col int) {
	if g.origin {
		row = min(g.bottom, row+g.top)
	}
	g.cursor = cursor{min(row, len(g.lines)-1), min(col, g.cols-1)}
}

func (g *grid) setRegion(top, bottom int) {
	bottom = min(bottom, len(g.lines)-1)
	if top >= bottom {
		top, bottom = 0, len(g.lines)-1
	}
	g.top, g.bottom = top, bottom
	g.cursor = cursor{row: top}
}
