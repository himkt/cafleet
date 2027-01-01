package detector

import (
	"regexp"
	"strings"
	"unicode"

	"github.com/himkt/cafleet/internal/screen"
	"github.com/rivo/uniseg"
)

const codexModalTailRows = 24

func codexWordBoundary(previous, next string, wordWidth, remaining, nextCell int, notification bool) (bool, int) {
	boundary := strings.HasSuffix(previous, "-") || strings.HasSuffix(previous, ":") && strings.HasPrefix(next, "{")
	if !notification {
		slashWrap := remaining == 1 && nextCell == 1 && wordWidth > remaining && strings.HasSuffix(previous, "/")
		return boundary || slashWrap, wordWidth
	}
	boundary = boundary || strings.HasSuffix(previous, "/") || strings.HasSuffix(previous, ":") && strings.HasPrefix(next, "[")
	joined := previous + next
	for rest, state := joined, -1; !boundary && len(rest) > len(next); {
		_, remaining, _, nextState := uniseg.FirstLineSegmentInString(rest, state)
		boundary = len(remaining) == len(next)
		rest, state = remaining, nextState
	}
	first, _, _, _ := uniseg.FirstLineSegmentInString(next, -1)
	return boundary, max(wordWidth, textWidth(strings.Trim(first, " ")))
}

func codexVisibleRowsCap(rows uint16) int { return max(0, min(int(rows), max(8, int(rows)*2/3))-2) }

func (r *directorRows) codexMenu(checkPartialApproval bool) bool {
	rows := r.view.Screen.Rows
	var first uint16
	if r.view.CursorKnown {
		first = uint16(min(max(0, int(rows)-codexModalTailRows), max(0, int(r.view.Screen.CursorRow)-codexModalTailRows+1)))
	}
	if checkPartialApproval && r.codexPartialApproval(first, rows) {
		return true
	}
	for row := first; row < rows; row++ {
		text := strings.TrimLeftFunc(r.at(row), unicode.IsSpace)
		if (text == "Select Model and Effort" || strings.HasPrefix(text, "Select Reasoning Effort")) && r.boldText(row, "Select") ||
			strings.HasPrefix(text, "enter select · esc back") && r.boldText(row, "enter") {
			return true
		}
	}
	return false
}

func (r *directorRows) scrollArrow(row uint16) string {
	cell := r.cell(row, r.view.PaintedCols-1)
	if cell.Dim && (cell.Contents == "↑" || cell.Contents == "↓") {
		return cell.Contents
	}
	return ""
}

func (r *directorRows) boldText(row uint16, text string) bool {
	cell, ok := r.cellAtText(row, text)
	return ok && cell.Bold
}

func (r *directorRows) codexShortcuts(row uint16) bool {
	return strings.HasPrefix(r.at(row), "  ← for agents · ? for shortcuts") && r.boldText(row, "←") && r.boldText(row, "?")
}

func (r *directorRows) codexWarningFooter(row uint16) bool {
	text := r.at(row)
	return strings.Contains(text, "⚠ ") && strings.Contains(text, " warning") && strings.Contains(text, "f2 to") && r.boldText(row, "f2")
}

func (r *directorRows) codexQueueHint(row uint16) (bool, bool) {
	text := r.at(row)
	key, _, _ := strings.Cut(strings.TrimLeft(text, " "), " ")
	if key != "t" && key != "ta" && key != "tab" {
		return false, false
	}
	tail, ok := strings.CutPrefix(text, "  tab to queue message")
	if !ok {
		tail, ok = strings.CutPrefix(text, "  tab to queue")
	}
	if !ok {
		return true, false
	}
	for col := uint16(2); col < 5; col++ {
		cell := r.cell(row, col)
		if !cell.Bold || cell.Dim || cell.Inverse {
			return true, false
		}
	}
	label := strings.TrimLeft(tail, " ")
	return true, tail == "" || len(label) < len(tail) && (strings.HasPrefix(label, "⚠ ") && r.codexWarningFooter(row) || r.codexRightSlot(row, text, label))
}

const codexTokens = `(?:[0-9]+|[0-9]+(?:\.[0-9]{1,2})?[KMBT])`
const codexTime = `(?:[0-9]+[sm]|[0-9]+h(?: [0-9]+m)?|[0-9]+d [0-9]+h [0-9]+m)`

var codexGoalLabel = regexp.MustCompile(`\A(?:Pursuing goal(?: \((?:` + codexTime + `|` + codexTokens + ` / ` + codexTokens + `)\))?|Goal achieved(?: \((?:` + codexTime + `|` + codexTokens + ` tokens)\))?)\z`)
var codexContextLabel = regexp.MustCompile(`\A(?:(?:0|[1-9][0-9]?|100)% context left|` + codexTokens + ` used)\z`)

func plainForeground(cell screen.Cell, color screen.Color) bool {
	return cell.Foreground == color && cell.Background.Kind == screen.ColorDefault && !cell.Bold && !cell.Dim && !cell.Inverse
}

func (r *directorRows) codexRightSlot(row uint16, text, label string) bool {
	inset := int(r.view.PaintedCols) - textWidth(text)
	if inset < 0 || inset > 2 {
		return false
	}
	contextInset := inset <= 1 || !r.view.CursorKnown && !r.view.AlternateScreenKnown
	secondary := r.cell(row, 5).Foreground
	hasStyle := func(before, field string, color screen.Color) bool {
		for _, cell := range r.textCells(row, before, field) {
			if !plainForeground(cell, color) {
				return false
			}
		}
		return true
	}
	before := text[:len(text)-len(label)]
	if codexContextLabel.MatchString(label) {
		return contextInset && hasStyle(before, label, secondary)
	}
	goal, context, hasContext := strings.Cut(label, " · ")
	if hasContext {
		if !contextInset || !codexContextLabel.MatchString(context) || !hasStyle(before+goal, label[len(goal):], secondary) {
			return false
		}
	} else if inset > 1 {
		return false
	}
	cells := r.textCells(row, before, goal)
	return codexGoalLabel.MatchString(goal) && len(cells) > 0 && hasStyle(before, goal, cells[0].Foreground)
}

func codexStatusItem(item string) bool {
	return strings.HasPrefix(item, "GPT-") || strings.HasPrefix(item, "gpt-") || strings.HasPrefix(item, "Context ") ||
		strings.HasPrefix(item, "/") || strings.HasPrefix(item, "~/") || strings.Contains(item, "% context left") || strings.Contains(item, "% used") || strings.Contains(item, " tokens")
}

func (r *directorRows) codexStatusItems(row uint16) bool {
	text := r.at(row)
	if status, ok := strings.CutPrefix(text, "  "); ok {
		for _, item := range strings.Split(status, " · ") {
			if codexStatusItem(item) {
				return true
			}
		}
	}
	return strings.Contains(text, "% context left")
}

func (r *directorRows) codexStatusContinuation(row uint16) bool {
	continued, ok := strings.CutPrefix(r.at(row), "  ")
	if !ok {
		return false
	}
	previous := r.at(row - 1)
	if strings.HasSuffix(previous, "·") {
		return true
	}
	if !strings.HasSuffix(previous, "-") {
		return false
	}
	return strings.IndexFunc(continued, func(ch rune) bool { return !strings.ContainsRune("0123456789abcdefABCDEF-", ch) }) < 0
}

func (r *directorRows) codexFooterAnchor(row uint16) (bool, bool) {
	if recognized, valid := r.codexQueueHint(row); recognized {
		return true, valid
	}
	if r.codexShortcuts(row) || r.codexWarningFooter(row) {
		return true, true
	}
	return false, false
}

func (r *directorRows) codexWrappedStatusTitle(row uint16, horizontalChat bool) bool {
	const separator = " · "
	next := row + 1
	if next >= r.view.Screen.Rows {
		return false
	}
	_, anchored := r.codexFooterAnchor(next)
	atBottom := next+1 == r.view.Screen.Rows
	if !anchored && !(atBottom && (horizontalChat && r.at(next) == "" || strings.TrimLeft(r.at(next), " ") == "Shell mode")) {
		return false
	}
	previous := r.at(row - 1)
	status, ok := strings.CutPrefix(previous, "  ")
	if !ok {
		return false
	}
	model, rest, ok := strings.Cut(status, separator)
	if !ok {
		return false
	}
	path, title, ok := strings.Cut(rest, separator)
	if !ok || title == "" || !(strings.HasPrefix(model, "GPT-") || strings.HasPrefix(model, "gpt-")) ||
		!(strings.HasPrefix(path, "/") || strings.HasPrefix(path, "~/")) || codexStatusItem(title) {
		return false
	}
	continued, ok := strings.CutPrefix(r.at(row), "  ")
	if !ok || continued == "" || strings.TrimLeftFunc(continued, unicode.IsSpace) != continued {
		return false
	}
	before := previous[:len(previous)-len(title)]
	color, ok := r.uniformForeground(row-1, before, title)
	if !ok {
		return false
	}
	for _, cell := range r.textCells(row-1, strings.TrimSuffix(before, separator), separator) {
		if cell.Foreground == color {
			return false
		}
	}
	for _, cells := range [][]screen.Cell{r.textCells(row-1, before, title), r.textCells(row, "  ", continued)} {
		for _, cell := range cells {
			if !plainForeground(cell, color) || cell.Italic || cell.Underline {
				return false
			}
		}
	}
	return true
}

func (r *directorRows) codexFooter(first uint16, shellPrompt *screen.Cell, horizontalChat bool) bool {
	var items, anchor bool
	for row := first; row < r.view.Screen.Rows; row++ {
		atBottom := row+1 == r.view.Screen.Rows
		if strings.TrimLeft(r.at(row), " ") == "Shell mode" {
			return items && !anchor && atBottom && shellPrompt != nil && r.codexShellFooter(row, *shellPrompt)
		}
		if items && !anchor && atBottom && r.at(row) == "" {
			break
		}
		if recognized, valid := r.codexFooterAnchor(row); recognized {
			if !valid {
				return false
			}
			anchor = true
		} else if !anchor && r.codexStatusItems(row) {
			items = true
		} else if anchor || !items || row == first || !(r.codexStatusContinuation(row) || r.codexWrappedStatusTitle(row, horizontalChat)) {
			return false
		}
	}
	return shellPrompt == nil && (anchor || items)
}

func (r *directorRows) codexShellFooter(row uint16, prompt screen.Cell) bool {
	const label = "Shell mode"
	text := r.at(row)
	before, ok := strings.CutSuffix(text, label)
	if !ok || len(text)+1 != int(r.view.PaintedCols) || prompt.Foreground.Kind == screen.ColorDefault {
		return false
	}
	for _, cell := range r.textCells(row, before, label) {
		if !plainForeground(cell, prompt.Foreground) {
			return false
		}
	}
	return true
}

func (r *directorRows) codexPrompt(row uint16) bool {
	prompt := r.cell(row, 0)
	return (prompt.Contents == "›" || prompt.Contents == "!") && prompt.Bold && !prompt.Dim && !prompt.Inverse && strings.TrimSpace(r.cell(row, 1).Contents) == ""
}

type codexClosure struct {
	row               uint16
	edge, blankStatus bool
}

func (r *directorRows) codexEditors(maxRows uint16) []editorCandidate {
	rows := r.view.Screen.Rows
	if !alternateScreen.accepts(r.view) || rows < 3 {
		return nil
	}
	shortcuts := rows - 1
	var closures []codexClosure
	for row := uint16(1); row < shortcuts; row++ {
		if r.at(row) == "" && r.codexFooter(row+1, nil, false) {
			closures = append(closures, codexClosure{row: row})
		}
	}
	if rows >= 4 && r.codexShortcuts(shortcuts) && r.at(shortcuts-2) == "" && r.at(shortcuts-1) == "" {
		closures = append(closures, codexClosure{row: shortcuts - 2, blankStatus: true})
	}
	if r.at(shortcuts) == "" {
		closures = append(closures, codexClosure{row: shortcuts, edge: true})
	}
	var editors []editorCandidate
	for top := uint16(1); top < rows; top++ {
		if r.at(top-1) != "" || !(r.codexPrompt(top) || r.scrollArrow(top) != "" && (r.editContinuation(top) || strings.HasPrefix(r.at(top), "› "))) {
			continue
		}
		for _, closure := range closures {
			if candidate, ok := r.codexInsetEditor(top, closure, maxRows, shortcuts); ok {
				editors = append(editors, candidate)
			}
		}
	}
	for top := uint16(1); top < rows-1; top++ {
		opening, ok := r.codexRuleColor(top - 1)
		prompt := r.codexPrompt(top)
		if !ok || !prompt && !(r.scrollArrow(top) != "" && r.editContinuation(top)) {
			continue
		}
		for bottom := top + 1; bottom < rows && bottom-top <= maxRows; bottom++ {
			if r.editContinuation(bottom) {
				continue
			}
			mode := promptMode(r.cell(top, 0))
			var shell *screen.Cell
			if mode == shellMode {
				cell := r.cell(top, 0)
				shell = &cell
			}
			if color, closed := r.codexRuleColor(bottom); closed && color == opening && r.codexFooter(bottom+1, shell, prompt && mode == chatMode) {
				editors = append(editors, editorCandidate{regionBounds{top, bottom}, !prompt, codexHorizontalRules, mode})
			}
			break
		}
	}
	return editors
}

func (r *directorRows) codexInsetEditor(top uint16, closure codexClosure, maxRows, shortcuts uint16) (editorCandidate, bool) {
	bottom := closure.row
	if bottom <= top || bottom-top > maxRows {
		return editorCandidate{}, false
	}
	for row := top + 1; row < bottom; row++ {
		if !r.editContinuation(row) {
			return editorCandidate{}, false
		}
	}
	if closure.blankStatus && (r.scrollArrow(bottom) != "" || r.view.Screen.Wrapped[bottom]) {
		return editorCandidate{}, false
	}
	if !closure.blankStatus && bottom == top+2 && bottom+1 == shortcuts && r.codexShortcuts(shortcuts) && r.at(top+1) == "" &&
		!r.distinctTrailingSpaces(top, "codex") && r.emptyPlaceholder(top, faint) {
		return editorCandidate{}, false
	}
	if closure.edge {
		if int(bottom-top) != codexVisibleRowsCap(r.view.Screen.Rows) {
			return editorCandidate{}, false
		}
		var scrolled bool
		for row := top; row < bottom; row++ {
			scrolled = scrolled || r.scrollArrow(row) != ""
		}
		if !scrolled {
			return editorCandidate{}, false
		}
	}
	return editorCandidate{regionBounds{top, bottom}, closure.edge || !r.codexPrompt(top), codexBlankInsets, promptMode(r.cell(top, 0))}, true
}

func (r *directorRows) codexRuleColor(row uint16) (screen.Color, bool) {
	style := styleOf(r.cell(row, 0))
	for _, cell := range r.view.Screen.Cells[row][:r.view.PaintedCols] {
		if cell.Contents != "─" || styleOf(cell) != style {
			return screen.Color{}, false
		}
	}
	return style.foreground, true
}

const codexApprovalTitle = "  Would you like to run the following command?"
const codexApprovalFooter = "  Press enter to confirm or esc to cancel"

func (r *directorRows) codexPartialApproval(first, end uint16) bool {
	for choice := first; choice < end; choice++ {
		label, ok := strings.CutPrefix(r.at(choice), "› ")
		if !ok || !(strings.HasPrefix(label, "1. Yes, proceed") || strings.HasPrefix(label, "2. Yes, and don't ask again") || strings.HasPrefix(label, "3. No, and tell Codex what to do differently")) {
			continue
		}
		focus := r.cell(choice, 0)
		if !focus.Inverse && (!focus.Bold || focus.Dim) {
			continue
		}
		for row := uint16(max(int(first), int(choice)-codexModalTailRows+1)); row < choice; row++ {
			if r.at(row) == codexApprovalTitle {
				return true
			}
		}
		for row := choice + 1; int(row) < min(int(end), int(choice)+codexModalTailRows); row++ {
			if r.at(row) == codexApprovalFooter {
				return true
			}
		}
	}
	return false
}

var codexDraftStart = regexp.MustCompile(`^[›!] `)
var codexDraftEnd = regexp.MustCompile(`^ *$`)

func codexDraftMatch(view View) *nativeMatch {
	lines := newScreenLines(view, 0)
	match := lines.composer(bounds{alternateScreen, codexDraftStart, codexDraftEnd, 40, cursorInsideRegion}, func(region formRegion) *nativeMatch {
		if region.line(codexDraftStart) == nil {
			return nil
		}
		return newNativeMatch("codex-composer-text", 40, composerTextKind, region)
	})
	if match != nil {
		bottom := match.region.bottom
		if codexDraftEnd.MatchString(typedRow(view, bottom-1)) {
			bottom--
		}
		match.composerBottom = &bottom
	}
	return match
}

const codexWhitespace = `[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]`
const codexNonspace = `[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]`
const codexInlineSpace = `[\t\v-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]`

var (
	codexApprovalStart = regexp.MustCompile(`^  Would you like to run the following command\?` + codexWhitespace + `*$`)
	codexApprovalEnd   = regexp.MustCompile(`^` + codexApprovalFooter + codexWhitespace + `*$`)
	codexEnvironment   = regexp.MustCompile(`^  Environment: ` + codexNonspace + `+` + codexWhitespace + `*$`)
	codexReason        = regexp.MustCompile(`^  Reason: ` + codexNonspace)
	codexCommand       = regexp.MustCompile(`^  \$ `)
	codexOperation     = regexp.MustCompile(`(?m)^  Reason: ` + codexNonspace + `[^\n]*\n(?:[^\n]*\n)*?^  \$ (?P<operation>` + codexNonspace + `[^\n]*(?:\n {2}` + codexInlineSpace + `*` + codexNonspace + `[^\n]*)*)\n(?:` + codexInlineSpace + `*\n){2}^[› ] 1\. Yes, proceed \(y\)` + codexInlineSpace + `*$`)
	codexFocus         = regexp.MustCompile(`^› [1-9]\. `)
	codexAllow         = regexp.MustCompile(`^[› ] 1\. (?P<label>Yes, proceed) \(y\)` + codexWhitespace + `*$`)
	codexDeny          = regexp.MustCompile(`^[› ] 3\. (?P<label>No, and tell Codex what to do differently) \(esc\)` + codexWhitespace + `*$`)
)

func codexInteractions(view View) []nativeMatch {
	match := newScreenLines(view, 0).form(bounds{alternateScreen, codexApprovalStart, codexApprovalEnd, 24, cursorInsideRegion}, codexApproval)
	if match == nil {
		return nil
	}
	return []nativeMatch{*match}
}

func codexApproval(region formRegion) *nativeMatch {
	for _, pattern := range []*regexp.Regexp{codexApprovalStart, codexEnvironment, codexReason, codexCommand} {
		if region.line(pattern) == nil {
			return nil
		}
	}
	value, ok := regionCapture(codexOperation, region.text()).capture("operation")
	if !ok {
		return nil
	}
	operation, ok := displayedOperation(value, "  ", true, "")
	if !ok {
		return nil
	}
	focus := region.line(codexFocus).focus(independentFocus)
	allow, hasAllow := region.line(codexAllow).choice("allow-once")
	deny, hasDeny := region.line(codexDeny).choice("deny-once")
	if focus == nil || !hasAllow || !hasDeny {
		return nil
	}
	match := newNativeMatch("codex-exec-approval", 100, permissionRequest, region)
	match.operation, match.focus, match.choices = &operation, focus, []nativeChoice{allow, deny}
	return match
}

func codexAnswerRules(request string) []string {
	if request != "codex-exec-approval" {
		return nil
	}
	return []string{"codex-exec-allow-y", "codex-exec-deny-digit"}
}
