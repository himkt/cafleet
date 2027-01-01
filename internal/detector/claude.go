package detector

import (
	"regexp"
	"strings"
	"unicode"

	"github.com/himkt/cafleet/internal/screen"
)

func (r *directorRows) claudeMenu() bool {
	for row := range r.view.Screen.Rows {
		text := r.at(row)
		if strings.HasPrefix(text, "  ←/→ to adjust · ") &&
			strings.HasSuffix(text, "Enter to save · Esc to cancel") {
			return true
		}
	}
	return false
}

func (r *directorRows) claudeBorder(row uint16, clipped bool) bool {
	text := r.at(row)
	color := r.cell(row, 0).Foreground
	width := textWidth(text)
	if !strings.HasPrefix(text, "─") || !r.claudeBorderWidth(width, color) {
		return false
	}
	if clipped {
		_, marker, ok := strings.Cut(text, " ↑ ")
		count, tail, hasCount := strings.Cut(marker, " more ")
		return ok && hasCount && count != "" && strings.Trim(count, "0123456789") == "" &&
			strings.HasPrefix(tail, "─")
	}
	if strings.Trim(text, "─") != "" {
		return false
	}
	for col := range uint16(width) {
		if r.cell(row, col).Foreground != color {
			return false
		}
	}
	return true
}

func (r *directorRows) claudeBorderWidth(width int, color screen.Color) bool {
	painted := int(r.view.PaintedCols)
	if color.Kind == screen.ColorDefault {
		return width == painted
	}
	return width >= max(0, painted-2) && width <= painted
}

func (r *directorRows) claudeOpeningBorder(row uint16) bool {
	if r.claudeBorder(row, false) {
		return true
	}
	text := r.at(row)
	border, ok := strings.CutSuffix(text, " ─")
	if !ok {
		return false
	}
	rule, name, ok := strings.Cut(border, " ")
	if !ok || !strings.HasPrefix(rule, "──") || strings.Trim(rule, "─") != "" ||
		name == "" || strings.TrimSpace(name) != name || strings.Trim(name, "─") == "" {
		return false
	}
	color := r.cell(row, 0).Foreground
	return r.claudeBorderWidth(textWidth(text), color) && r.hasForeground(row, "", text, color)
}

func (r *directorRows) claudePrompt(row uint16) bool {
	glyph := r.cell(row, 0).Contents
	return r.view.Screen.Cols > 1 && (glyph == "❯" || glyph == "!") && r.cell(row, 1).Contents == "\u00a0"
}

func (r *directorRows) claudeEditors(maxRows uint16) []editorCandidate {
	var editors []editorCandidate
	for top := range r.view.Screen.Rows {
		clipped := r.claudeBorder(top, true)
		if !clipped && !(top > 0 && r.claudePrompt(top) && r.claudeOpeningBorder(top-1)) {
			continue
		}
		limit := top + min(maxRows, r.view.Screen.Rows-top)
		bottom := top + 1
		for bottom < limit && !r.claudeBorder(bottom, false) && r.editContinuation(bottom) {
			bottom++
		}
		if bottom >= limit || !r.claudeBorder(bottom, false) {
			continue
		}
		opening, firstEdit := top, top+1
		if !clipped {
			opening, firstEdit = top-1, top
		}
		color := r.cell(opening, 0).Foreground
		if firstEdit >= bottom || r.cell(bottom, 0).Foreground != color ||
			textWidth(r.at(opening)) != textWidth(r.at(bottom)) ||
			(color.Kind == screen.ColorDefault && !r.claudeHasModeFooter(bottom)) {
			continue
		}
		editors = append(editors, editorCandidate{
			editable: regionBounds{top: firstEdit, bottom: bottom},
			clipped:  clipped,
			layout:   claudeFrame,
			mode:     promptMode(r.cell(firstEdit, 0)),
		})
	}
	return editors
}

func (r *directorRows) claudeHasModeFooter(closure uint16) bool {
	for row := closure + 1; row < r.view.Screen.Rows; row++ {
		if !claudeModeFooter.MatchString(r.at(row)) {
			continue
		}
		for tail := row + 1; tail < r.view.Screen.Rows; tail++ {
			switch strings.TrimLeft(r.at(tail), " ") {
			case "", "Update available! Run: mise upgrade claude",
				"tmux focus-events off · add 'set -g focus-events on' to ~/.tmux.conf and reattach for focus tracking":
			default:
				return false
			}
		}
		return true
	}
	return false
}

func (r *directorRows) claudeReservedRowsFor(edit regionBounds, source string) uint16 {
	end := r.view.Screen.Rows
	switch source {
	case "director":
	case "member":
		for end > edit.bottom+1 && r.at(end-1) == "" {
			end--
		}
	default:
		panic("invalid Claude composer source: " + source)
	}
	return 1 + (end - edit.bottom)
}

func (r *directorRows) claudeBareEditorEmpty(row, footerStart, footerEnd uint16) bool {
	glyph := r.cell(row, 0).Foreground
	if glyph.Kind == screen.ColorDefault {
		return true
	}
	for footerEnd > footerStart {
		footerEnd--
		text := r.at(footerEnd)
		mode, _, _ := strings.Cut(text, " · ")
		mode = strings.TrimSuffix(mode, " (shift+tab to cycle)")
		if !(strings.HasPrefix(mode, "  ⏵⏵ ") || strings.HasPrefix(mode, "  ⏸ ")) ||
			!strings.HasSuffix(mode, " mode on") {
			continue
		}
		const hint = " · esc to interrupt"
		prefix := claudeInterruptHint.FindStringIndex(text)
		if prefix != nil {
			return r.hasForeground(footerEnd, text[:prefix[0]], hint, glyph)
		}
		return false
	}
	return false
}

func (r *directorRows) claudeCompetingPrompt(edit regionBounds, clipped bool) bool {
	opening := edit.top
	if clipped {
		opening--
	}
	for row := range r.view.Screen.Rows {
		if (row < opening || row >= edit.bottom) && (r.claudePrompt(row) || r.claudeBorder(row, true)) {
			return true
		}
	}
	return false
}

const (
	claudeSpaceRunes = `\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}`
	claudeSpace      = `[` + claudeSpaceRunes + `]`
	claudeNonspace   = `[^` + claudeSpaceRunes + `]`
	claudeInline     = `[\t\x{b}-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]`
	claudeLineEnd    = claudeSpace + `*$`
	claudeLineBreak  = claudeInline + `*\n`
	claudeBlankRows  = `(?:` + claudeLineBreak + `)*`

	claudePermissionFooterText = ` (?:Esc to cancel · Tab to amend|tab to amend · (?:ctrl\+x r to report unwanted prompt · )?esc to cancel)`
	claudeNumberedTitleSuffix  = `(?:` + claudeSpace + `+[0-9]+ of [0-9]+)?`
	claudeOperationBlock       = `(?m)^╌{3,}\n(?P<operation> [^\n]+(?:\n [^\n]+)*)\n╌{3,}`
	claudeProceed              = ` Do you want to proceed\?`
	claudePermissionEnd        = claudeBlankRows + claudePermissionFooterText + claudeInline + `*\z`
	claudeComposerTextRule     = "claude-composer-text"
	claudeAutoCheckRule        = "claude-auto-check-permission"
	claudeStartupRule          = "claude-auto-startup"
	claudeDefaultNudgeRule     = "claude-auto-default-nudge"
	claudeQuestionRule         = "claude-ask-user-question"
	claudeQuestionReviewRule   = "claude-ask-user-question-review"
)

var (
	claudeInterruptHint      = regexp.MustCompile(` · esc to interrupt(?: · |$)`)
	claudeModeFooter         = regexp.MustCompile(`^  (?:⏵⏵ auto mode on \(shift\+tab to cycle\)|⏸ manual mode on)(?: · gh auth login for PR status)?(?: · (?:esc to interrupt|\? for shortcuts))?(?: · ← for agents)?$`)
	claudeDraftStart         = regexp.MustCompile(`^(?:[❯!]\x{a0}|─+ ↑ [0-9]+ more ─)`)
	claudeDraftEnd           = regexp.MustCompile(`^─+$`)
	claudeChatPrompt         = regexp.MustCompile(`^❯\x{a0}`)
	claudeTranscript         = regexp.MustCompile(`^  Showing detailed transcript · ctrl\+o to toggle`)
	claudePermissionFooter   = regexp.MustCompile(`^` + claudePermissionFooterText + claudeLineEnd)
	claudeBashTitle          = regexp.MustCompile(`^ Bash command` + claudeNumberedTitleSuffix + claudeLineEnd)
	claudeProceedLine        = regexp.MustCompile(`^` + claudeProceed + claudeLineEnd)
	claudeDelimitedOperation = regexp.MustCompile(claudeOperationBlock + `$`)
	claudeNumberedFocus      = regexp.MustCompile(`^ ❯ [1-9]\. `)
)

func claudeDraftMatch(view View) *nativeMatch {
	rule := bounds{screen: eitherScreen, start: claudeDraftStart, end: claudeDraftEnd, maxRows: 60, cursor: cursorInsideRegion}
	found := newScreenLines(view, 0).composer(rule, func(region formRegion) *nativeMatch {
		if region.line(claudeDraftStart) == nil {
			return nil
		}
		return newNativeMatch(claudeComposerTextRule, 40, composerTextKind, region)
	})
	if found != nil {
		found.verifiedNoninteraction = true
		bottom := found.region.bottom
		if claudeDraftEnd.MatchString(typedRow(view, bottom-1)) {
			bottom--
		}
		found.composerBottom = &bottom
	}
	return found
}

func claudeInteractions(view View) []nativeMatch {
	lines := newScreenLines(view, '│')
	var matches []nativeMatch
	add := func(found *nativeMatch) {
		if found != nil {
			matches = append(matches, *found)
		}
	}
	add(claudeAutoCheckNotice(lines))
	add(claudeAutoCheckPermission(lines))
	add(claudeTabbedQuestion(lines))
	for _, form := range claudeNumberedForms {
		add(form.observe(lines))
	}
	add(claudeAutoStartup(lines))
	add(claudeAutoEnvWizard(lines))
	add(claudeAutoDefaultNudge(lines))
	add(claudeQuestionPendingNotice(lines))
	add(claudeAskQuestion(lines))
	add(claudeAskQuestionReview(lines))
	return matches
}

func claudeAutoCheckNotice(lines *screenLines) *nativeMatch {
	return claudeQuestionForm(lines, "claude-auto-check-notice", claudeAutoCheckNoticeBounds, claudeAutoCheckExplanation)
}

func claudeAutoCheckPermission(lines *screenLines) *nativeMatch {
	return lines.form(claudeAutoCheckBounds, func(region formRegion) *nativeMatch {
		if region.line(claudeAutoCheckBounds.start) == nil {
			return nil
		}
		operation, ok := claudeReadOperation(claudeAutoCheckOperation, region.text())
		if !ok || strings.TrimSpace(operation) == "" {
			return nil
		}
		marker := region.line(claudeAutoCheckMarker)
		allow, hasAllow := region.line(claudeAutoCheckYes).choice("allow-once")
		deny, hasDeny := region.line(claudeAutoCheckNo).choice("deny-once")
		if marker == nil || !hasAllow || !hasDeny || (marker.index != allow.line && marker.index != deny.line) {
			return nil
		}
		found := newNativeMatch(claudeAutoCheckRule, 100, permissionRequest, region)
		found.operation = &operation
		found.choices = []nativeChoice{allow, deny}
		found.focus = marker.focus(markerFocus)
		return found
	})
}

func claudeReadOperation(pattern *regexp.Regexp, text string) (string, bool) {
	operation, ok := regionCapture(pattern, text).capture("operation")
	if !ok {
		return "", false
	}
	return displayedOperation(operation, " ", false, "")
}

var (
	claudeAutoCheckNoticeBounds = bounds{
		screen:  eitherScreen,
		start:   regexp.MustCompile(`^  Auto mode can't check actions in this session` + claudeLineEnd),
		end:     regexp.MustCompile(`^  enter to stay in auto mode · shift\+tab to leave for accept edits mode and stop · esc to cancel` + claudeLineEnd),
		maxRows: 24, cursor: cursorInsideRegion,
	}
	claudeAutoCheckExplanation = regexp.MustCompile(`^  You can stay in auto mode and approve each action that needs the check yourself\.` + claudeLineEnd)
	claudeAutoCheckBounds      = bounds{
		screen: eitherScreen, start: regexp.MustCompile(`^ Bash command` + claudeLineEnd),
		end: claudePermissionFooter, maxRows: 24, cursor: cursorInsideRegion,
	}
	claudeAutoCheckOperation = regexp.MustCompile(claudeOperationBlock + `\n` +
		claudeBlankRows + ` Auto mode can't check actions in this session, so this one needs your approval` + claudeLineBreak +
		claudeBlankRows + claudeProceed + claudeLineBreak +
		` [❯ ] No` + claudeLineBreak + ` [❯ ] Yes` + claudeLineBreak + claudePermissionEnd)
	claudeAutoCheckMarker = regexp.MustCompile(`^ ❯ `)
	claudeAutoCheckYes    = regexp.MustCompile(`^ [❯ ] (?P<label>Yes)` + claudeLineEnd)
	claudeAutoCheckNo     = regexp.MustCompile(`^ [❯ ] (?P<label>No)` + claudeLineEnd)
)

type claudeNumberedForm struct {
	rule, answerStem   string
	title, allow, deny *regexp.Regexp
	operation          func(formRegion) (string, bool, bool)
}

func claudeNumberedChoice(digit, label string) *regexp.Regexp {
	return regexp.MustCompile(`^ [❯ ] ` + digit + `\. (?P<label>` + label + `)` + claudeLineEnd)
}

var (
	claudeYesOnce = claudeNumberedChoice("1", "Yes")
	claudeNoTwo   = claudeNumberedChoice("2", "No")
	claudeNoThree = claudeNumberedChoice("3", "No")
	claudeNoFour  = claudeNumberedChoice("4", "No")

	claudeEditTitle     = regexp.MustCompile(`^ Edit file` + claudeNumberedTitleSuffix + claudeLineEnd)
	claudeCreateTitle   = regexp.MustCompile(`^ Create file` + claudeNumberedTitleSuffix + claudeLineEnd)
	claudeNumberedForms = []claudeNumberedForm{
		{"claude-bash-permission", "claude-bash", claudeBashTitle, claudeYesOnce, claudeNoFour,
			claudeDelimitedForm(claudeApprovalRequired, claudeProceedLine)},
		{"claude-auto-ask-permission", "claude-auto-ask", claudeBashTitle, claudeYesOnce, claudeNoTwo, claudeAskOperation},
		{"claude-bash-permission-auto-tip", "claude-bash-auto-tip", claudeBashTitle, claudeYesOnce, claudeNoFour, claudeAutoTipOperation},
		{
			"claude-read-outside-permission", "claude-read-outside",
			regexp.MustCompile(`^ Read outside the working directories` + claudeLineEnd),
			claudeNumberedChoice("4", "Yes, but ask again next time"),
			claudeNumberedChoice("3", "No, and ask again next time"),
			claudeDelimitedForm(claudeReadOutsidePrompt, claudeReadOutsideAlways, claudeReadOutsideBlock),
		},
		{"claude-bash-permission-no-tip", "claude-bash-no-tip", claudeBashTitle, claudeYesOnce, claudeNoThree,
			claudeDelimitedForm(claudeProceedLine, claudeBashNoTipSecondChoice)},
		{
			"claude-read-file-permission", "claude-read-file",
			regexp.MustCompile(`^ Read file` + claudeNumberedTitleSuffix + claudeLineEnd),
			claudeYesOnce, claudeNoThree, claudeReadFileOperation,
		},
		{"claude-edit-file-permission", "claude-edit-file", claudeEditTitle, claudeYesOnce, claudeNoThree,
			claudeFileOperation(claudeEditTitle, claudeEditPrompt)},
		{"claude-create-file-permission", "claude-create-file", claudeCreateTitle, claudeYesOnce, claudeNoThree,
			claudeFileOperation(claudeCreateTitle, claudeCreatePrompt)},
	}
)

func (form claudeNumberedForm) observe(lines *screenLines) *nativeMatch {
	rule := bounds{screen: eitherScreen, start: form.title, end: claudePermissionFooter, maxRows: 24, cursor: cursorInsideRegion}
	return lines.form(rule, func(region formRegion) *nativeMatch {
		if region.line(form.title) == nil {
			return nil
		}
		operation, boundedFocus, ok := form.operation(region)
		if !ok {
			return nil
		}
		marker := region.line(claudeNumberedFocus)
		allow, hasAllow := region.line(form.allow).choice("allow-once")
		deny, hasDeny := region.line(form.deny).choice("deny-once")
		if marker == nil || !hasAllow || !hasDeny ||
			(boundedFocus && (marker.index < allow.line || marker.index > deny.line)) {
			return nil
		}
		found := newNativeMatch(form.rule, 100, permissionRequest, region)
		found.operation = &operation
		found.choices = []nativeChoice{allow, deny}
		found.focus = marker.focus(independentFocus)
		return found
	})
}

func claudeDelimitedForm(required ...*regexp.Regexp) func(formRegion) (string, bool, bool) {
	return func(region formRegion) (string, bool, bool) {
		if !claudeHasLines(region, required...) {
			return "", false, false
		}
		operation, ok := claudeReadOperation(claudeDelimitedOperation, region.text())
		return operation, false, ok
	}
}

func claudeHasLines(region formRegion, patterns ...*regexp.Regexp) bool {
	for _, pattern := range patterns {
		if region.line(pattern) == nil {
			return false
		}
	}
	return true
}

const claudeBashToolRule = `Bash\([^` + claudeSpaceRunes + `()][^()\n]*\)`

var (
	claudeApprovalRequired      = regexp.MustCompile(`^ This command requires approval` + claudeLineEnd)
	claudeReadOutsidePrompt     = regexp.MustCompile(`^ Allow this read outside the working directories\?` + claudeLineEnd)
	claudeReadOutsideAlways     = claudeNumberedChoice("1", "Yes, and keep allowing any reads outside the working directories")
	claudeReadOutsideBlock      = claudeNumberedChoice("2", "No, and block reads outside the working directories from now on")
	claudeBashNoTipSecondChoice = regexp.MustCompile(`^ [❯ ] 2\. Yes, and (?:always allow access to ` +
		claudeNonspace + `.* from this project|don’t ask again for: ` + claudeNonspace + `.*)` + claudeLineEnd)

	claudeGutterAsk  = regexp.MustCompile(`^ │ Ask rule ` + claudeNonspace)
	claudeAllowAuto  = regexp.MustCompile(`^ /permissions to let auto mode decide` + claudeLineEnd)
	claudeAskRequest = regexp.MustCompile(claudeOperationBlock + `\n` + claudeBlankRows +
		` (?:Rule (?:Bash|` + claudeBashToolRule + `) from user settings (?:` +
		`says to ask\.` + claudeLineBreak + ` /permissions to update rules|` +
		`overrides auto mode\.` + claudeLineBreak + ` /permissions to let auto mode decide)|` +
		`Ask rule ` + claudeBashToolRule + ` overrides auto mode for this command\.` + claudeLineBreak +
		` /permissions to let auto mode decide)` + claudeLineBreak +
		claudeBlankRows + claudeProceed + claudeLineBreak +
		` [❯ ] 1\. Yes` + claudeLineBreak + ` [❯ ] 2\. No` + claudeLineBreak + claudePermissionEnd)
	claudeAutoTipRequest = regexp.MustCompile(claudeOperationBlock + `\n` +
		claudeBlankRows + claudeProceed + claudeLineBreak +
		`^ [❯ ] 1\. Yes` + claudeLineBreak +
		`^ [❯ ] 2\. Yes, and (?:always allow access to ` + claudeNonspace + `.* from this project|` +
		`don’t ask again for: (?:` + claudeNonspace + `.* \*|(?P<exact>` + claudeNonspace +
		`.*)(?:\n {6}(?P<continuation>` + claudeNonspace + `.*))?))` + claudeLineBreak +
		`^ [❯ ] 3\. Yes, and switch to auto mode · auto mode handles` +
		`(?: these |` + claudeLineBreak + ` {6}these | these` + claudeLineBreak + ` {6})prompts for you` + claudeLineBreak +
		`^ [❯ ] 4\. No` + claudeLineBreak + claudePermissionEnd)

	claudeSecondChoice        = regexp.MustCompile(`^ [❯ ] 2\. `)
	claudeReadDirectoryChoice = regexp.MustCompile(`^ [❯ ] 2\. Yes, allow reading from ` + claudeNonspace)
	claudeReadFileRequest     = regexp.MustCompile(`(?m)^╌{3,}\n Read\(` + claudeNonspace + `[^\n]*\)` + claudeLineBreak +
		`╌{3,}\n` + claudeBlankRows + claudeProceed + claudeLineBreak +
		`^ [❯ ] 1\. Yes` + claudeLineBreak +
		`^ [❯ ] 2\. Yes, and switch to accept edits \(auto-approve file edits and common file commands\) for this session` + claudeLineBreak +
		`^ [❯ ] 3\. No` + claudeLineBreak + claudePermissionEnd)
	claudeEditPrompt      = regexp.MustCompile(`^ Do you want to make this edit to ` + claudeNonspace + `.*\?` + claudeLineEnd)
	claudeCreatePrompt    = regexp.MustCompile(`^ Do you want to create ` + claudeNonspace + `.*\?` + claudeLineEnd)
	claudeFileAcceptEdits = regexp.MustCompile(`^ [❯ ] 2\. Yes, and switch to accept edits ` + claudeNonspace)
)

func claudeAskOperation(region formRegion) (string, bool, bool) {
	if region.line(claudeProceedLine) == nil {
		return "", false, false
	}
	gutter := claudeHasLines(region, claudeGutterAsk, claudeAllowAuto)
	pattern := claudeAskRequest
	if gutter {
		pattern = claudeDelimitedOperation
	}
	operation, ok := claudeReadOperation(pattern, region.text())
	return operation, !gutter, ok
}

func claudeAutoTipOperation(region formRegion) (string, bool, bool) {
	request := regionCapture(claudeAutoTipRequest, region.text())
	value, ok := request.capture("operation")
	if !ok {
		return "", false, false
	}
	operation, ok := displayedOperation(value, " ", false, "")
	if !ok || strings.TrimSpace(operation) == "" {
		return "", false, false
	}
	if exact, ok := request.capture("exact"); ok {
		expected := strings.TrimRightFunc(exact, unicode.IsSpace)
		if continuation, ok := request.capture("continuation"); ok {
			expected += " " + strings.TrimRightFunc(continuation, unicode.IsSpace)
		}
		if operation != expected {
			return "", false, false
		}
	}
	return operation, true, true
}

func claudeReadFileOperation(region formRegion) (string, bool, bool) {
	if !claudeHasLines(region, claudeProceedLine, claudeSecondChoice) {
		return "", false, false
	}
	text := region.text()
	operation, ok := claudeReadOperation(claudeDelimitedOperation, text)
	directory := region.line(claudeReadDirectoryChoice) != nil
	return operation, !directory, ok && (directory || regionCapture(claudeReadFileRequest, text) != nil)
}

func claudeFileOperation(title, prompt *regexp.Regexp) func(formRegion) (string, bool, bool) {
	path := regexp.MustCompile(`(?m)` + strings.TrimSuffix(title.String(), "$") +
		`\n (?P<operation>[^\n]*` + claudeNonspace + `)` + claudeSpace + `*\n╌{3,}$`)
	return func(region formRegion) (string, bool, bool) {
		if !claudeHasLines(region, prompt, claudeFileAcceptEdits) {
			return "", false, false
		}
		operation, ok := regionCapture(path, region.text()).capture("operation")
		return operation, false, ok
	}
}

var (
	claudeTabbedBounds = bounds{
		screen:  eitherScreen,
		start:   regexp.MustCompile(`^  Ask  ` + claudeNonspace + `.*  Submit` + claudeLineEnd),
		end:     regexp.MustCompile(`^  ↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel` + claudeLineEnd),
		maxRows: 60, cursor: cursorAny,
	}
	claudeTabbedFocus  = regexp.MustCompile(`^  ❯ [1-9]\. ` + claudeNonspace)
	claudeTabbedOther  = regexp.MustCompile(`^  [❯ ] [1-9]\. Type something else` + claudeLineEnd)
	claudeTabbedReview = regexp.MustCompile(`(?m)^  [❯ ] 1\. Submit answers` + claudeLineBreak +
		`  [❯ ] 2\. Cancel` + claudeInline + `*$`)

	claudeStartupBounds = bounds{
		screen:  eitherScreen,
		start:   regexp.MustCompile(`^  Teach auto mode about your environment\?` + claudeLineEnd),
		end:     regexp.MustCompile(`^  Enter to confirm · Esc to cancel` + claudeLineEnd),
		maxRows: 14, cursor: cursorInsideRegion,
	}
	claudeStartupMarker   = regexp.MustCompile(`^  ❯ [1-9]\. `)
	claudeStartupYes      = regexp.MustCompile(`^  [❯ ] 1\. Yes` + claudeLineEnd)
	claudeStartupNotNow   = regexp.MustCompile(`^  [❯ ] 2\. (?P<label>Not now)` + claudeLineEnd)
	claudeStartupDontShow = regexp.MustCompile(`^  [❯ ] 3\. (?P<label>Don't show again)` + claudeLineEnd)

	claudeWizardBounds = bounds{
		screen:  eitherScreen,
		start:   regexp.MustCompile(`^   Teach auto mode about your environment\?` + claudeLineEnd),
		end:     regexp.MustCompile(`^   ←/→ to change · Enter to continue · Esc to cancel` + claudeLineEnd),
		maxRows: 14, cursor: cursorInsideRegion,
	}
	claudeWizardMarker = regexp.MustCompile(`^   ❯ ` + claudeNonspace)

	claudeNudgeBounds = bounds{
		screen:  eitherScreen,
		start:   regexp.MustCompile(`^ Make auto mode your default permission mode\?` + claudeLineEnd),
		end:     regexp.MustCompile(`^   (?:❯ |  )No, keep ` + claudeNonspace + `.*$`),
		maxRows: 10, cursor: cursorInsideRegion,
	}
	claudeNudgeAccept  = regexp.MustCompile(`^   (?:❯ |  )(?P<label>Yes, set auto mode as my default permission mode)` + claudeLineEnd)
	claudeNudgeDecline = regexp.MustCompile(`^   (?:❯ |  )(?P<label>No, keep ` + claudeNonspace + `.*?)` + claudeLineEnd)

	claudePendingNotice = regexp.MustCompile(`^Claude has a question for you — it shows once you send or clear what you're typing\.` + claudeLineEnd)
	claudeCheckboxStart = regexp.MustCompile(`^(?: |←` + claudeSpace + `+)[☐☒✔]` + claudeSpace + claudeNonspace)
	claudeAskBounds     = bounds{
		screen: eitherScreen, start: claudeCheckboxStart,
		end:     regexp.MustCompile(`^Enter to select · (?:[^·]+ · )+Esc to cancel` + claudeLineEnd),
		maxRows: 60, cursor: cursorAny,
	}
	claudeAskChat         = regexp.MustCompile(`^(?:❯ |  )[1-9]\. Chat about this` + claudeLineEnd)
	claudeAskReviewBounds = bounds{
		screen: eitherScreen, start: claudeCheckboxStart,
		end:     regexp.MustCompile(`^(?:❯ |  )[1-9]\. Cancel` + claudeLineEnd),
		maxRows: 60, cursor: cursorAny,
	}
	claudeReviewHeader = regexp.MustCompile(`^Review your answers` + claudeLineEnd)
	claudeReviewSubmit = regexp.MustCompile(`^(?:❯ |  )[1-9]\. Submit answers` + claudeLineEnd)
)

func claudeTabbedQuestion(lines *screenLines) *nativeMatch {
	if lines.contains(claudeChatPrompt) || lines.contains(claudeTranscript) {
		return nil
	}
	return lines.form(claudeTabbedBounds, func(region formRegion) *nativeMatch {
		if !claudeHasLines(region, claudeTabbedBounds.start, claudeTabbedBounds.end, claudeTabbedFocus) {
			return nil
		}
		if region.line(claudeTabbedOther) != nil {
			return newNativeMatch(claudeQuestionRule, 100, question, region)
		}
		if regionCapture(claudeTabbedReview, region.text()) == nil {
			return nil
		}
		return newNativeMatch(claudeQuestionReviewRule, 100, question, region)
	})
}

func claudeAutoStartup(lines *screenLines) *nativeMatch {
	return lines.form(claudeStartupBounds, func(region formRegion) *nativeMatch {
		if !claudeHasLines(region, claudeStartupBounds.start, claudeStartupBounds.end, claudeStartupYes) {
			return nil
		}
		marker := region.line(claudeStartupMarker)
		notNow, hasNotNow := region.line(claudeStartupNotNow).choice("not-now")
		dontShow, hasDontShow := region.line(claudeStartupDontShow).choice("dont-show-again")
		if marker == nil || !hasNotNow || !hasDontShow {
			return nil
		}
		found := newNativeMatch(claudeStartupRule, 100, question, region)
		found.choices = []nativeChoice{notNow, dontShow}
		found.focus = marker.focus(independentFocus)
		return found
	})
}

func claudeAutoEnvWizard(lines *screenLines) *nativeMatch {
	return claudeQuestionForm(lines, "claude-auto-env-setup-wizard", claudeWizardBounds, claudeWizardMarker)
}

func claudeAutoDefaultNudge(lines *screenLines) *nativeMatch {
	if lines.contains(claudeChatPrompt) {
		return nil
	}
	return lines.form(claudeNudgeBounds, func(region formRegion) *nativeMatch {
		if region.line(claudeNudgeBounds.start) == nil {
			return nil
		}
		marker := region.line(claudeWizardMarker)
		accept, hasAccept := region.line(claudeNudgeAccept).choice("accept")
		decline, hasDecline := region.line(claudeNudgeDecline).choice("decline")
		if marker == nil || !hasAccept || !hasDecline {
			return nil
		}
		found := newNativeMatch(claudeDefaultNudgeRule, 100, question, region)
		found.choices = []nativeChoice{accept, decline}
		found.focus = marker.focus(markerFocus)
		return found
	})
}

func claudeQuestionPendingNotice(lines *screenLines) *nativeMatch {
	if !lines.contains(claudeChatPrompt) || lines.contains(claudeTranscript) {
		return nil
	}
	rule := bounds{screen: eitherScreen, start: claudePendingNotice, end: claudePendingNotice, maxRows: 1, cursor: cursorAny}
	return claudeQuestionForm(lines, "claude-question-pending-notice", rule)
}

func claudeAskQuestion(lines *screenLines) *nativeMatch {
	if lines.contains(claudeChatPrompt) || lines.contains(claudeTranscript) {
		return nil
	}
	return claudeQuestionForm(lines, claudeQuestionRule, claudeAskBounds, claudeAskChat)
}

func claudeAskQuestionReview(lines *screenLines) *nativeMatch {
	if lines.contains(claudeChatPrompt) || lines.contains(claudeTranscript) {
		return nil
	}
	return claudeQuestionForm(lines, claudeQuestionReviewRule, claudeAskReviewBounds, claudeReviewHeader, claudeReviewSubmit)
}

func claudeQuestionForm(lines *screenLines, id string, rule bounds, required ...*regexp.Regexp) *nativeMatch {
	return lines.form(rule, func(region formRegion) *nativeMatch {
		if !claudeHasLines(region, rule.start, rule.end) || !claudeHasLines(region, required...) {
			return nil
		}
		return newNativeMatch(id, 100, question, region)
	})
}

func claudeAnswerRules(requestRule string) []string {
	switch requestRule {
	case claudeAutoCheckRule:
		return []string{"claude-auto-check-allow", "claude-auto-check-deny"}
	case claudeDefaultNudgeRule:
		return []string{"claude-auto-default-decline"}
	case claudeStartupRule:
		return []string{"claude-auto-env-setup-not-now-digit", "claude-auto-env-setup-dont-show-again-digit"}
	}
	for _, form := range claudeNumberedForms {
		if requestRule == form.rule {
			return []string{form.answerStem + "-allow-digit", form.answerStem + "-deny-digit"}
		}
	}
	return nil
}
