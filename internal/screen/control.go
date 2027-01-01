package screen

func (m *Model) control(b byte) {
	g := m.active()
	switch b {
	case '\b':
		g.cursor.col = max(0, g.cursor.col-1)
	case '\t':
		g.cursor.col = min(g.cols-1, (g.cursor.col/8+1)*8)
	case '\n', '\v', '\f':
		g.moveRow(1, true)
	case '\r':
		g.cursor.col = 0
	}
}

func (m *Model) dispatchCSI(p *parser, final byte) {
	if p.prefixLen != 0 {
		if p.prefix[0] == '?' {
			switch final {
			case 'h', 'l':
				m.privateModes(p, final == 'h')
			case 'J':
				m.eraseDisplay(p.value(0, 0))
			case 'K':
				m.eraseLine(p.value(0, 0))
			}
		}
		return
	}
	g := m.active()
	count := p.value(0, 1)
	switch final {
	case '@':
		row := &g.lines[g.cursor.row]
		col := g.cursor.col
		row.insert(col, count)
		if col < g.cols && row.cells[col].WideContinuation {
			// Repair a split wide cell while preserving the shifted suffix.
			row.delete(col, 1)
			row.insert(col, 1)
		}
	case 'A':
		g.moveRow(-count, false)
	case 'B':
		g.moveRow(count, false)
	case 'C':
		g.cursor.col = min(g.cols-1, g.cursor.col+count)
	case 'D':
		g.cursor.col = max(0, g.cursor.col-count)
	case 'E':
		g.moveRow(count, false)
		g.cursor.col = 0
	case 'F':
		g.moveRow(-count, false)
		g.cursor.col = 0
	case 'G', '`':
		g.cursor.col = min(g.cols-1, count-1)
	case 'H', 'f':
		g.place(count-1, p.value(1, 1)-1)
	case 'J':
		m.eraseDisplay(p.value(0, 0))
	case 'K':
		m.eraseLine(p.value(0, 0))
	case 'L', 'M':
		if g.inRegion() {
			shiftRows(g.lines[g.cursor.row:g.bottom+1], count, final == 'L')
		}
	case 'P':
		g.lines[g.cursor.row].delete(g.cursor.col, count)
	case 'S':
		g.scrollUp(count)
	case 'T':
		shiftRows(g.lines[g.top:g.bottom+1], count, true)
	case 'X':
		g.lines[g.cursor.row].erase(g.cursor.col, min(g.cols, g.cursor.col+count), m.style)
	case 'b':
		if m.lastChar != 0 {
			for range count {
				m.print(m.lastChar)
			}
		}
	case 'd':
		g.cursor.row = min(len(g.lines)-1, count-1)
	case 'm':
		m.setStyle(p)
	case 'r':
		g.setRegion(count-1, p.value(1, len(g.lines))-1)
	}
}

func (m *Model) privateModes(p *parser, enabled bool) {
	for i := range p.paramLen {
		param := p.param(i)
		if len(param) != 1 {
			continue
		}
		switch param[0] {
		case 6:
			g := m.active()
			g.origin = enabled
			g.place(0, 0)
		case 25:
			m.hideCursor = !enabled
		case 47:
			m.usingAlternate = enabled
		case 1049:
			if enabled {
				m.saveCursor()
				m.alternate = newGrid(len(m.primary.lines), m.primary.cols, false)
				m.usingAlternate = true
			} else {
				m.usingAlternate = false
				m.restoreCursor()
			}
		case 2004:
			m.bracketedPaste = enabled
		case 2026:
			if !p.paramOverflow && p.prefixLen == 1 {
				m.synchronizedOutput = enabled
			}
		}
	}
}

func (m *Model) eraseDisplay(mode int) {
	g := m.active()
	switch mode {
	case 0:
		for i := g.cursor.row + 1; i < len(g.lines); i++ {
			g.lines[i].clear(m.style)
		}
		m.eraseLine(0)
	case 1:
		for i := 0; i < g.cursor.row; i++ {
			g.lines[i].clear(m.style)
		}
		m.eraseLine(1)
	case 2:
		for i := range g.lines {
			g.lines[i].clear(m.style)
		}
	case 3:
		g.rowsScrolled = 0
	}
}

func (m *Model) eraseLine(mode int) {
	g := m.active()
	row := &g.lines[g.cursor.row]
	switch mode {
	case 0:
		row.erase(g.cursor.col, g.cols, m.style)
	case 1:
		row.erase(0, min(g.cursor.col+1, g.cols), m.style)
	case 2:
		row.clear(m.style)
	}
}

func (m *Model) setStyle(p *parser) {
	for i := 0; i < p.paramLen; i++ {
		param := p.param(i)
		if param[0] == 38 || param[0] == 48 {
			color, used, ok := extendedColor(p, i)
			if !ok {
				if len(param) == 1 || used != 0 {
					return
				}
				continue
			}
			if param[0] == 38 {
				m.style.Foreground = color
			} else {
				m.style.Background = color
			}
			i += used
			continue
		}
		if len(param) == 1 {
			m.style.applyAttribute(param[0])
		}
	}
}

func (c *Cell) applyAttribute(code int) {
	switch {
	case code == 0:
		*c = Cell{}
	case code == 1, code == 2, code == 22:
		c.Bold, c.Dim = code == 1, code == 2
	case code == 3, code == 23:
		c.Italic = code == 3
	case code == 4, code == 24:
		c.Underline = code == 4
	case code == 7, code == 27:
		c.Inverse = code == 7
	case code >= 30 && code <= 37:
		c.Foreground = indexed(code - 30)
	case code >= 40 && code <= 47:
		c.Background = indexed(code - 40)
	case code >= 90 && code <= 97:
		c.Foreground = indexed(code - 82)
	case code >= 100 && code <= 107:
		c.Background = indexed(code - 92)
	case code == 39:
		c.Foreground = Color{}
	case code == 49:
		c.Background = Color{}
	}
}

func indexed(index int) Color {
	return Color{Kind: ColorIndexed, Index: uint8(index)}
}

func extendedColor(p *parser, i int) (Color, int, bool) {
	param := p.param(i)
	var values [4]int
	if len(param) > 1 {
		if param[1] == 5 && len(param) == 3 || param[1] == 2 && len(param) == 5 {
			copy(values[:], param[1:])
			color, ok := decodeColor(values)
			if !ok {
				return Color{}, -1, false
			}
			return color, 0, true
		}
		return Color{}, 0, false
	}
	if i+1 >= p.paramLen || len(p.param(i+1)) != 1 {
		return Color{}, 0, false
	}
	values[0] = p.param(i + 1)[0]
	used := 0
	switch values[0] {
	case 5:
		used = 2
	case 2:
		used = 4
	default:
		return Color{}, 0, false
	}
	if i+used >= p.paramLen {
		return Color{}, 0, false
	}
	for j := 1; j < used; j++ {
		entry := p.param(i + j + 1)
		if len(entry) != 1 {
			return Color{}, 0, false
		}
		values[j] = entry[0]
	}
	color, ok := decodeColor(values)
	return color, used, ok
}

func decodeColor(values [4]int) (Color, bool) {
	if values[1] > 255 || values[2] > 255 || values[3] > 255 {
		return Color{}, false
	}
	if values[0] == 5 {
		return indexed(values[1]), true
	}
	return Color{Kind: ColorRGB, R: uint8(values[1]), G: uint8(values[2]), B: uint8(values[3])}, true
}
