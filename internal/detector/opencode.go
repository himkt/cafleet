package detector

import (
	"regexp"
	"strings"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/screen"
)

const (
	opencodePermission        = "opencode-shell-permission"
	opencodeCompactPermission = "opencode-shell-permission-compact"
	opencodeReject            = "opencode-reject-reason"
	opencodeCompactReject     = "opencode-reject-reason-compact"
	opencodeTextRule          = "opencode-composer-text"
	opencodeSpace             = `\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}`
	opencodeSeparator         = " · "
)

// Shell and esc normal are reserved footer labels.
const opencodeAgentName = `(?:[A-RT-Za-df-z0-9][^·]*|` +
	`S(?:[^h·][^·]*)?|Sh(?:[^e·][^·]*)?|She(?:[^l·][^·]*)?|Shel(?:[^l·][^·]*)?|Shell[^·]+|` +
	`e(?:[^s·][^·]*)?|es(?:[^c·][^·]*)?|esc(?:[^ ·][^·]*)?|esc (?:[^n·][^·]*)?|` +
	`esc n(?:[^o·][^·]*)?|esc no(?:[^r·][^·]*)?|esc nor(?:[^m·][^·]*)?|` +
	`esc norm(?:[^a·][^·]*)?|esc norma(?:[^l·][^·]*)?|esc normal[^·]+)`

var (
	opencodeChatFooter = regexp.MustCompile(`^(?:[^` + opencodeSpace + `] esc (?:interrupt|stop) · )?` +
		`(?:ctrl\+x q [0-9]+ pending · )?` + opencodeAgentName + opencodeSeparator)
	opencodeUsage       = regexp.MustCompile(`^[0-9]+(?:\.[0-9]+)?[KMB]? \([0-9]+%\)$`)
	opencodeCost        = regexp.MustCompile(`^\$[0-9]+\.[0-9]{2}$`)
	opencodeDigits      = regexp.MustCompile(`^[0-9]+$`)
	opencodeDraftStart  = regexp.MustCompile(`^(?:[^┃].*)?$`)
	opencodeDraftEnd    = regexp.MustCompile(`^(?:[^┃]|$)`)
	opencodeDraftGutter = regexp.MustCompile(`\A[^\n]*\n┃ `)
)

func (r *directorRows) opencodeMenu() bool {
	for row := uint16(0); row < r.view.Screen.Rows; row++ {
		title := strings.TrimSpace(r.at(row))
		if title == "Commands" || title == "Select model" {
			if cell, ok := r.cellAtText(row, title); ok && cell.Bold && cell.Background.Kind != screen.ColorDefault {
				return true
			}
		}
	}
	return false
}

func (r *directorRows) opencodeEditors(maxRows uint16) []editorCandidate {
	rows := r.view.Screen.Rows
	if rows < 4 || (r.view.AlternateScreenKnown && r.view.Screen.AlternateScreen) {
		return nil
	}
	edit := func(row uint16) bool {
		text := r.at(row)
		return text == "┃" || strings.HasPrefix(text, "┃ ")
	}
	var candidates []editorCandidate
	for top := uint16(1); top < rows-2; top++ {
		if !edit(top) || r.at(top-1) != "" {
			continue
		}
		gutter := r.cell(top, 0).Foreground
		if gutter.Kind == screen.ColorDefault {
			continue
		}
		bottom := top + 1
		for bottom < rows && edit(bottom) && r.cell(bottom, 0).Foreground == gutter {
			bottom++
		}
		if bottom >= rows-1 || bottom-top > maxRows || r.at(bottom) != "" {
			continue
		}
		footer := bottom + 1
		var mode string
		switch {
		case r.opencodeModeLine(footer, gutter):
			mode = chatMode
		case r.opencodeShellMode(footer):
			mode = shellMode
		default:
			continue
		}
		candidates = append(candidates, editorCandidate{
			editable: regionBounds{top: top, bottom: bottom},
			layout:   opencodeMini,
			mode:     mode,
		})
	}
	return candidates
}

func (r *directorRows) opencodeShellMode(row uint16) bool {
	text := r.at(row)
	const idlePrefix = "Shell · "
	const busyControl = "esc interrupt · "
	spinner, afterSpinner, split := strings.Cut(text, " ")
	var prefix string
	switch {
	case split && utf8.RuneCountInString(spinner) == 1 && strings.HasPrefix(afterSpinner, busyControl):
		prefix = text[:len(spinner)+1+len(busyControl)]
	case strings.HasPrefix(text, idlePrefix):
		prefix = idlePrefix
	default:
		return false
	}
	tail, ok := strings.CutPrefix(text[len(prefix):], "esc normal")
	if !ok || (tail != "" && !strings.HasPrefix(tail, opencodeSeparator)) {
		return false
	}
	key, ok := r.uniformForeground(row, prefix, "esc")
	if !ok {
		return false
	}
	hint, ok := r.uniformForeground(row, text[:len(prefix)+len("esc")], " normal")
	return ok && hint != key && (prefix == idlePrefix || r.hasForeground(row, text[:len(spinner)+1], "esc", key))
}

func (r *directorRows) opencodeModeLine(row uint16, gutter screen.Color) bool {
	const menu = " · ctrl+p menu"
	text := r.at(row)
	if !opencodeChatFooter.MatchString(text) {
		return false
	}
	first, _, _ := strings.Cut(text, opencodeSeparator)
	separators := r.textCells(row, first, opencodeSeparator)
	secondary := separators[0].Foreground
	key := func(before, label string) bool {
		cells := r.textCells(row, before, label)
		if len(cells) == 0 || cells[0].Foreground == secondary {
			return false
		}
		for _, cell := range cells[1:] {
			if cell.Foreground != cells[0].Foreground {
				return false
			}
		}
		return true
	}

	hasMenu := strings.HasSuffix(text, menu)
	prefix := 0
	spinner, control, split := strings.Cut(first, " ")
	if split && utf8.RuneCountInString(spinner) == 1 && (control == "esc interrupt" || control == "esc stop") {
		if !key(text[:len(spinner)+1], control) {
			return false
		}
		prefix = len(first) + len(opencodeSeparator)
	} else if !hasMenu && !r.opencodeCompactIdleFooter(row, first, secondary, gutter) {
		return false
	}
	const pendingKey = "ctrl+x q"
	const pendingTrailer = " pending · "
	if pending, ok := strings.CutPrefix(text[prefix:], pendingKey+" "); ok {
		count, _, ok := strings.Cut(pending, pendingTrailer)
		if !ok || strings.HasPrefix(count, "0") || !opencodeDigits.MatchString(count) || !key(text[:prefix], pendingKey) {
			return false
		}
		hintStart := prefix + len(pendingKey)
		hintEnd := hintStart + 1 + len(count) + len(pendingTrailer)
		if !r.hasForeground(row, text[:hintStart], text[hintStart:hintEnd], secondary) {
			return false
		}
		prefix = hintEnd
	}
	tail := text[prefix:]
	agent, _, ok := strings.Cut(tail, opencodeSeparator)
	if !ok || !opencodeChatFooter.MatchString(tail) || gutter == secondary ||
		!r.hasForeground(row, text[:prefix], agent, gutter) ||
		!r.hasForeground(row, text[:prefix+len(agent)], opencodeSeparator, secondary) {
		return false
	}
	return !hasMenu || (key(text[:len(text)-len("ctrl+p menu")], "ctrl+p") &&
		r.hasForeground(row, text[:len(text)-len(" menu")], " menu", secondary))
}

func (r *directorRows) opencodeCompactIdleFooter(row uint16, agent string, secondary, gutter screen.Color) bool {
	const maxColsWithoutCost = 57
	const maxColsWithCost = 61
	if r.view.PaintedCols > maxColsWithCost {
		return false
	}
	text := r.at(row)
	modelStart := len(agent) + len(opencodeSeparator)
	fields := strings.Split(text[modelStart:], opencodeSeparator)
	if len(fields) < 3 || len(fields) > 4 {
		return false
	}
	model, usage, provider := fields[0], fields[1], fields[2]
	withPercent := opencodeUsage.MatchString(usage)
	if len(fields) == 3 {
		if r.view.PaintedCols > maxColsWithoutCost || !withPercent {
			return false
		}
	} else if !opencodeCost.MatchString(fields[3]) || (!withPercent && !opencodeDigits.MatchString(usage)) {
		return false
	}
	if model == "" || provider == "" {
		return false
	}
	color, ok := r.uniformForeground(row, text[:modelStart], model)
	modelEnd := modelStart + len(model)
	return ok && color != secondary && color != gutter &&
		r.hasForeground(row, text[:modelEnd], text[modelEnd:], secondary)
}

func (r *directorRows) opencodePlaceholder(row, footer uint16) bool {
	first, _, ok := strings.Cut(r.at(footer), opencodeSeparator)
	if !ok {
		return false
	}
	secondary := r.textCells(footer, first, opencodeSeparator)[0].Foreground
	placeholder, ok := strings.CutPrefix(r.at(row), "┃ ")
	return ok && strings.TrimSpace(placeholder) != "" && r.hasForeground(row, "┃ ", placeholder, secondary)
}

func (r *directorRows) opencodeEmptyPadding(row uint16) bool {
	if r.view.PaintedCols <= 2 {
		return false
	}
	margin := r.cell(row, 1).Foreground
	for col := uint16(2); col < r.view.PaintedCols; col++ {
		cell := r.cell(row, col)
		if strings.TrimSpace(cell.Contents) != "" || cell.Foreground != margin {
			return false
		}
	}
	return true
}

func opencodeDraftMatch(view View) *nativeMatch {
	lines := newScreenLines(view, 0)
	rule := bounds{
		screen: primaryScreen, start: opencodeDraftStart, end: opencodeDraftEnd,
		maxRows: 40, cursor: cursorInsideRegion,
	}
	return lines.composer(rule, func(region formRegion) *nativeMatch {
		if regionCapture(opencodeDraftGutter, region.text()) == nil {
			return nil
		}
		match := newNativeMatch(opencodeTextRule, 40, composerTextKind, region)
		bottom := region.bounds.bottom
		if opencodeDraftEnd.MatchString(typedRow(view, bottom-1)) {
			bottom--
		}
		match.composerBottom = &bottom
		return match
	})
}

type opencodePermissionForm struct {
	id, margin                                                     string
	bounds                                                         bounds
	heading, operation, commandFrame, controls, focus, allow, deny *regexp.Regexp
}

func newOpencodePermissionForm(id, margin, heading, footer string) opencodePermissionForm {
	space := `[` + opencodeSpace + `]`
	nonSpace := `[^` + opencodeSpace + `]`
	command := margin + `\$ `
	options := margin + ` Allow once   (?:Always allow   )?Reject`
	quotedFooter := regexp.QuoteMeta(footer)
	return opencodePermissionForm{
		id: id, margin: margin,
		bounds: bounds{
			screen: primaryScreen, maxRows: 24, cursor: cursorAny,
			start: regexp.MustCompile(`^` + margin + `△ Permission required` + space + `*$`),
			end:   regexp.MustCompile(margin + quotedFooter + space + `*$`),
		},
		heading:      regexp.MustCompile(`^` + heading + `(?:` + space + `|$)`),
		operation:    regexp.MustCompile(`(?m)^` + command + `(?P<operation>` + nonSpace + `[^\n]*(?:\n` + margin + nonSpace + `[^\n]*)*)(?:\n *(?:█ *)?)*\n` + margin + ` Allow once   `),
		commandFrame: regexp.MustCompile(`(?m)^` + heading + ` +█ *\n(?: *█ *\n)*` + command + `[^\n]*█ *(?:\n` + margin + nonSpace + `[^\n]*█ *)*(?:\n *(?:█ *)?)*\n` + margin + ` Allow once   `),
		controls:     regexp.MustCompile(`(?m)^` + options + `(?: +` + quotedFooter + ` *| *(?:\n *)*\n` + margin + quotedFooter + ` *)\z`),
		focus:        regexp.MustCompile(`^` + options + `(?: +` + quotedFooter + `)?` + space + `*$`),
		allow:        regexp.MustCompile(`^` + margin + ` (?P<label>Allow once)   `),
		deny:         regexp.MustCompile(`(?:Allow once|Always allow)   (?P<label>Reject)(?: |$)`),
	}
}

func (form opencodePermissionForm) match(lines *screenLines) *nativeMatch {
	return lines.form(form.bounds, func(region formRegion) *nativeMatch {
		if region.line(form.bounds.start) == nil || region.line(form.heading) == nil {
			return nil
		}
		text := region.text()
		value, ok := regionCapture(form.operation, text).capture("operation")
		if !ok {
			return nil
		}
		operation, ok := displayedOperation(value, form.margin, form.margin != "", "█")
		if !ok || regionCapture(form.commandFrame, text) == nil || regionCapture(form.controls, text) == nil {
			return nil
		}
		focus := region.line(form.focus)
		allow := region.line(form.allow)
		deny := region.line(form.deny)
		if focus == nil || allow == nil || deny == nil {
			return nil
		}
		allowChoice, allowOK := allow.choice("allow-once")
		denyChoice, denyOK := deny.choice("deny-once")
		if !allowOK || !denyOK {
			return nil
		}
		match := newNativeMatch(form.id, 100, permissionRequest, region)
		match.operation = &operation
		match.choices = []nativeChoice{allowChoice, denyChoice}
		match.focus = focus.focus(backgroundFocus)
		return match
	})
}

var (
	opencodeRegularForm  = newOpencodePermissionForm(opencodePermission, "  ", "   # Shell command", "⇆ select  enter confirm  esc reject")
	opencodeCompactForm  = newOpencodePermissionForm(opencodeCompactPermission, "", "# Shell command", "pgup/pgdn scroll")
	opencodeRejectBounds = bounds{
		screen: primaryScreen, maxRows: 24, cursor: cursorAny,
		start: regexp.MustCompile(`^  △ Reject permission[` + opencodeSpace + `]*$`),
		end:   regexp.MustCompile(`  enter confirm  esc cancel[` + opencodeSpace + `]*$`),
	}
	opencodeCompactRejectBounds = bounds{
		screen: primaryScreen, maxRows: 24, cursor: cursorAny,
		start: regexp.MustCompile(`^△ Reject permission[` + opencodeSpace + `]*$`),
		end:   regexp.MustCompile(`^enter reject esc back[` + opencodeSpace + `]*$`),
	}
	opencodeRejectBody        = regexp.MustCompile(`(?m)^  △ Reject permission *(?:\n *)*\n  Tell OpenCode what to do differently *(?:\n *)*\n  Tell OpenCode what to do differently(?: {2,}enter confirm  esc cancel *| *(?:\n *)*\n  enter confirm  esc cancel *)\z`)
	opencodeCompactRejectBody = regexp.MustCompile(`(?m)^△ Reject permission *(?:\n *)*\nTell OpenCode what to do differently *(?:\n *)*\nenter reject esc back *\z`)
)

func opencodeRejectMatch(lines *screenLines, rule bounds, body *regexp.Regexp, id, request string) *nativeMatch {
	return lines.form(rule, func(region formRegion) *nativeMatch {
		if region.line(rule.start) == nil || regionCapture(body, region.text()) == nil {
			return nil
		}
		match := newNativeMatch(id, 100, permissionContinuation, region)
		match.continues = &request
		return match
	})
}

func opencodeInteractions(view View) []nativeMatch {
	lines := newScreenLines(view, 0)
	var matches []nativeMatch
	add := func(match *nativeMatch) {
		if match != nil {
			matches = append(matches, *match)
		}
	}
	add(opencodeRegularForm.match(lines))
	add(opencodeRejectMatch(lines, opencodeRejectBounds, opencodeRejectBody, opencodeReject, opencodePermission))
	if view.PaintedCols >= 36 {
		add(opencodeCompactForm.match(lines))
		add(opencodeRejectMatch(lines, opencodeCompactRejectBounds, opencodeCompactRejectBody, opencodeCompactReject, opencodeCompactPermission))
	}
	return matches
}

func opencodeAnswerRules(requestRule string) []string {
	switch requestRule {
	case opencodePermission:
		return []string{"opencode-shell-allow-once", "opencode-shell-deny-once"}
	case opencodeCompactPermission:
		return []string{"opencode-shell-compact-allow-once", "opencode-shell-compact-deny-once"}
	default:
		return nil
	}
}
