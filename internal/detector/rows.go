package detector

import (
	"strings"
	"unicode"

	"github.com/himkt/cafleet/internal/screen"
	"github.com/mattn/go-runewidth"
)

const (
	claudeFrame          = "claude_frame"
	codexBlankInsets     = "codex_blank_insets"
	codexHorizontalRules = "codex_horizontal_rules"
	opencodeMini         = "opencode_mini"
	chatMode             = "chat"
	shellMode            = "shell"
)

type editorCandidate struct {
	editable regionBounds
	clipped  bool
	layout   string
	mode     string
}

type directorRows struct {
	view View
	text []string
}

func newDirectorRows(view View) *directorRows {
	r := &directorRows{view: view, text: make([]string, view.Screen.Rows)}
	for row, cells := range view.Screen.Cells {
		r.text[row] = strings.TrimRight(paintedText(cells), " ")
	}
	return r
}

func cellText(cell screen.Cell) string {
	if cell.Contents == "" {
		return " "
	}
	return cell.Contents
}

func paintedText(cells []screen.Cell) string {
	var text strings.Builder
	for _, cell := range cells {
		if !cell.WideContinuation {
			text.WriteString(cellText(cell))
		}
	}
	return text.String()
}

func typedRow(view View, row uint16) string {
	return strings.TrimRightFunc(paintedText(view.Screen.Cells[row]), unicode.IsSpace)
}

func (r *directorRows) at(row uint16) string { return r.text[row] }

func (r *directorRows) cell(row, col uint16) screen.Cell { return r.view.Screen.Cells[row][col] }

func (r *directorRows) cellAtText(row uint16, needle string) (screen.Cell, bool) {
	start := strings.Index(r.at(row), needle)
	if start < 0 || needle == "" {
		return screen.Cell{}, false
	}
	return r.textCells(row, r.at(row)[:start], needle)[0], true
}

func (r *directorRows) textCells(row uint16, before, text string) []screen.Cell {
	start := len(before)
	end := start + len(text)
	if end > len(r.at(row)) {
		panic("style range exceeds painted row")
	}
	var cells []screen.Cell
	var offset int
	for _, cell := range r.view.Screen.Cells[row] {
		if offset >= end {
			break
		}
		if cell.WideContinuation {
			continue
		}
		if offset >= start {
			cells = append(cells, cell)
		}
		offset += len(cellText(cell))
	}
	return cells
}

func (r *directorRows) hasForeground(row uint16, before, text string, color screen.Color) bool {
	for _, cell := range r.textCells(row, before, text) {
		if cell.Foreground != color {
			return false
		}
	}
	return true
}

func (r *directorRows) uniformForeground(row uint16, before, text string) (screen.Color, bool) {
	cells := r.textCells(row, before, text)
	if len(cells) == 0 || cells[0].Foreground.Kind == screen.ColorDefault {
		return screen.Color{}, false
	}
	color := cells[0].Foreground
	for _, cell := range cells[1:] {
		if cell.Foreground != color {
			return screen.Color{}, false
		}
	}
	return color, true
}

func (r *directorRows) editContinuation(row uint16) bool {
	return r.at(row) == "" || strings.HasPrefix(r.at(row), "  ")
}

func (r *directorRows) cursorInside(edit regionBounds) bool {
	s := r.view.Screen
	return !r.view.CursorKnown || edit.contains(s.CursorRow) && s.CursorCol >= 2 && s.CursorCol <= s.Cols
}

func promptMode(cell screen.Cell) string {
	if cell.Contents == "!" {
		return shellMode
	}
	return chatMode
}

func suggestionOnly(view View, row, col uint16, isSuggestion func(screen.Cell) bool) bool {
	cells := view.Screen.Cells[row][col:]
	for len(cells) > 0 && cellText(cells[len(cells)-1]) == " " {
		cells = cells[:len(cells)-1]
	}
	for _, cell := range cells {
		if !cell.WideContinuation && !isSuggestion(cell) {
			return false
		}
	}
	return true
}

func (r *directorRows) emptyPlaceholder(row uint16, style func(screen.Cell) bool) bool {
	for _, cell := range r.view.Screen.Cells[row][2:] {
		if strings.TrimSpace(cell.Contents) != "" {
			return suggestionOnly(r.view, row, 2, style)
		}
	}
	return false
}

type cellStyle struct {
	foreground, background                screen.Color
	bold, dim, italic, underline, inverse bool
}

func styleOf(cell screen.Cell) cellStyle {
	return cellStyle{cell.Foreground, cell.Background, cell.Bold, cell.Dim, cell.Italic, cell.Underline, cell.Inverse}
}

func (r *directorRows) distinctTrailingSpaces(row uint16, backend string) bool {
	end := r.view.PaintedCols
	start := end
	for start > 2 && cellText(r.cell(row, start-1)) == " " {
		start--
	}
	padding := end - 1
	if backend == "opencode" && start == 2 {
		padding = 1
	} else {
		for col := end; col > start; col-- {
			cell := r.cell(row, col-1)
			if cell.Contents == "" && !cell.WideContinuation {
				padding = col - 1
				break
			}
		}
	}
	cursor, block := claudeCursor(r.view, row)
	style := styleOf(r.cell(row, padding))
	for col := start; col < end; col++ {
		cell := r.cell(row, col)
		if cell.Contents == " " && !(backend == "claude" && block && col == cursor) && (cell.Inverse || styleOf(cell) != style) {
			return true
		}
	}
	return false
}

var textColumns runewidth.Condition

func textWidth(text string) int { return textColumns.StringWidth(text) }
