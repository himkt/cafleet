package detector

import (
	"fmt"
	"regexp"
	"slices"
	"strings"

	"github.com/himkt/cafleet/internal/screen"
)

type View struct {
	Screen                            screen.Snapshot
	PaintedCols                       uint16
	CursorKnown, AlternateScreenKnown bool
}

type Observation struct {
	Kind, RuleID, MatchEvidence string
	Operation                   *string
	Choices                     []string
	VerifiedNoninteraction      bool
	ContinuesRuleID             *string
}

type ComposerContext struct {
	Source, Phase, Operation string
	FitCols                  uint16
	ExpectedChunks           []string
}

type ComposerInspection struct {
	Observation             Observation
	Guard, Comparison       string
	Clipped, Scrolled, Fits bool
	Submission              ComposerSubmissionEvidence
}

type ComposerSubmissionEvidence struct {
	Occupancy, Layout                   string
	EditableTop, EditableBottom         uint16
	StructuralBare, DisjointInteraction bool
}

type AnswerMatch struct {
	FocusedChoiceID *string
	ChoiceLabels    map[string]string
}

const (
	permissionRequest      = "permission_request"
	permissionContinuation = "permission_continuation"
	question               = "question"
	unknownInteraction     = "unknown_interaction"
	composerTextKind       = "composer_text"
	composerEmpty          = "composer_empty"
)

type nativeChoice struct {
	id, label string
	line      int
	cells     []cellPosition
}

type focusStyle uint8

const (
	independentFocus focusStyle = iota
	markerFocus
	backgroundFocus
)

type nativeFocus struct {
	line  int
	style focusStyle
}

type nativeMatch struct {
	id, kind               string
	priority               int
	region                 regionBounds
	operation              *string
	choices                []nativeChoice
	focus                  *nativeFocus
	continues              *string
	verifiedNoninteraction bool
	composerBottom         *uint16
}

func newNativeMatch(id string, priority int, kind string, r formRegion) *nativeMatch {
	return &nativeMatch{id: id, priority: priority, kind: kind, region: r.bounds}
}

type editorSpec struct {
	maxRows                                       uint16
	minRows, minCols                              uint16
	prompt, idle, firstPrefix, continuationPrefix *regexp.Regexp
	scrollMarker, footer                          *regexp.Regexp
	footerRows                                    uint16
	screen                                        screenSelector
	idleCursor                                    cursorRule
	suggestion                                    func(screen.Cell) bool
	interactions                                  func(View) []nativeMatch
	draftMatch                                    func(View) *nativeMatch
	answerRules                                   func(string) []string
}

func faint(cell screen.Cell) bool { return cell.Dim }

func openCodeSuggestion(cell screen.Cell) bool {
	return cell.Foreground == (screen.Color{Kind: screen.ColorRGB, R: 128, G: 128, B: 128})
}

var editorSpecs = map[string]editorSpec{
	"claude": {
		minRows: 9, minCols: 80,
		maxRows: 60, prompt: regexp.MustCompile(`^❯\x{a0}`), idle: regexp.MustCompile(`^❯\x{a0} *$`),
		firstPrefix: regexp.MustCompile(`^[❯!]\x{a0}`), continuationPrefix: regexp.MustCompile(`^  `),
		scrollMarker: regexp.MustCompile(`^─+ ↑ [0-9]+ more ─.*$`),
		idleCursor:   cursorAtEnd, suggestion: faint, interactions: claudeInteractions,
		draftMatch: claudeDraftMatch, answerRules: claudeAnswerRules,
	},
	"codex": {
		minRows: 5, minCols: 40,
		maxRows: 40, prompt: regexp.MustCompile(`^› `), idle: regexp.MustCompile(`^›  *$`),
		firstPrefix: regexp.MustCompile(`^[›!] `), continuationPrefix: regexp.MustCompile(`^  `),
		scrollMarker: regexp.MustCompile(` *[↑↓]$`), screen: alternateScreen,
		idleCursor: cursorAtEnd, suggestion: faint, interactions: codexInteractions,
		draftMatch: codexDraftMatch, answerRules: codexAnswerRules,
	},
	"opencode": {
		minRows: 4, minCols: 40,
		maxRows: 40, prompt: regexp.MustCompile(`^┃ `), idle: regexp.MustCompile(`^┃  *$`),
		firstPrefix: regexp.MustCompile(`^┃ `), continuationPrefix: regexp.MustCompile(`^┃ `),
		footer: opencodeChatFooter, footerRows: 3,
		screen: primaryScreen, idleCursor: cursorAfterPrompt, suggestion: openCodeSuggestion,
		interactions: opencodeInteractions, draftMatch: opencodeDraftMatch, answerRules: opencodeAnswerRules,
	},
}

func checkedEditor(backend string, view View) (editorSpec, error) {
	spec, ok := editorSpecs[backend]
	if !ok {
		return editorSpec{}, fmt.Errorf("unknown detector backend %q", backend)
	}
	s := view.Screen
	if s.Rows == 0 || s.Cols == 0 || view.PaintedCols == 0 || view.PaintedCols > s.Cols || len(s.Cells) != int(s.Rows) || len(s.Wrapped) != int(s.Rows) {
		return editorSpec{}, fmt.Errorf("invalid detector screen geometry")
	}
	for row, cells := range s.Cells {
		if len(cells) != int(s.Cols) {
			return editorSpec{}, fmt.Errorf("invalid detector screen width at row %d", row)
		}
	}
	if view.CursorKnown && (s.CursorRow >= s.Rows || s.CursorCol > s.Cols) {
		return editorSpec{}, fmt.Errorf("invalid detector cursor (%d, %d)", s.CursorRow, s.CursorCol)
	}
	return spec, nil
}

func labels(match nativeMatch) []string {
	labels := make([]string, 0, len(match.choices))
	for _, choice := range match.choices {
		labels = append(labels, choice.label)
	}
	return labels
}

func equalOperation(left, right *string) bool {
	return left == nil && right == nil || left != nil && right != nil && *left == *right
}

func reduceMatches(view View, matches []nativeMatch) (Observation, regionBounds) {
	if len(matches) == 0 {
		return Observation{Kind: "unknown", RuleID: "unmatched-screen", MatchEvidence: "absent"}, regionBounds{}
	}
	var lowest uint16
	if cursorFree(view) {
		for _, match := range matches {
			if match.composerBottom != nil {
				lowest = max(lowest, *match.composerBottom)
			}
		}
	}
	var best *nativeMatch
	var conflict, interaction bool
	for i := range matches {
		match := &matches[i]
		if lowest > 0 && match.composerBottom != nil && *match.composerBottom != lowest {
			continue
		}
		isInteraction := match.kind == permissionRequest || match.kind == question || match.kind == unknownInteraction
		if best == nil || match.priority > best.priority {
			best, conflict, interaction = match, false, isInteraction
			continue
		}
		if match.priority != best.priority {
			continue
		}
		interaction = interaction || isInteraction
		conflict = conflict || match.kind != best.kind || !equalOperation(match.operation, best.operation) || !slices.Equal(labels(*match), labels(*best))
		if match.id < best.id {
			best = match
		}
	}
	if conflict {
		kind := "unknown"
		if interaction {
			kind = unknownInteraction
		}
		return Observation{Kind: kind, RuleID: best.id, MatchEvidence: "conflicting"}, best.region
	}
	return Observation{best.kind, best.id, "complete", best.operation, labels(*best), best.verifiedNoninteraction, best.continues}, best.region
}

func Observe(backend string, view View) (Observation, error) {
	inspection, err := InspectComposer(backend, view, ComposerContext{Source: "member", Phase: "admission", Operation: "prompt", FitCols: view.Screen.Cols})
	return inspection.Observation, err
}

func MatchAnswers(backend string, view View, observed Observation) (map[string]AnswerMatch, error) {
	answers, _, err := matchAnswers(backend, view, observed)
	return answers, err
}

func MatchAnswersWithRegion(backend string, view View, observed Observation) (map[string]AnswerMatch, *PermissionRegion, error) {
	answers, bounds, err := matchAnswers(backend, view, observed)
	if err != nil || len(answers) == 0 {
		return answers, nil, err
	}
	return answers, capturePermissionRegion(view, bounds, observed.RuleID), nil
}

func matchAnswers(backend string, view View, observed Observation) (map[string]AnswerMatch, regionBounds, error) {
	spec, err := checkedEditor(backend, view)
	if err != nil {
		return nil, regionBounds{}, err
	}
	result := make(map[string]AnswerMatch)
	rules := spec.answerRules(observed.RuleID)
	if observed.MatchEvidence != "complete" || len(rules) == 0 {
		return result, regionBounds{}, nil
	}
	matches := spec.interactions(view)
	live, region := reduceMatches(view, matches)
	if live.MatchEvidence != observed.MatchEvidence || live.RuleID != observed.RuleID || live.Kind != observed.Kind ||
		!equalOperation(live.Operation, observed.Operation) || !slices.Equal(live.Choices, observed.Choices) {
		return result, regionBounds{}, nil
	}
	for _, match := range matches {
		if match.id != observed.RuleID || match.region != region {
			continue
		}
		if match.focus == nil {
			return nil, regionBounds{}, fmt.Errorf("answerable form %s has no focus anchor", match.id)
		}
		answer := AnswerMatch{
			FocusedChoiceID: focusedChoice(view, match),
			ChoiceLabels:    make(map[string]string, len(match.choices)),
		}
		for _, choice := range match.choices {
			answer.ChoiceLabels[choice.id] = choice.label
		}
		for _, id := range rules {
			result[id] = answer
		}
		break
	}
	return result, region, nil
}

func focusedChoice(view View, match nativeMatch) *string {
	var focused *string
	for _, choice := range match.choices {
		var candidate bool
		switch match.focus.style {
		case independentFocus:
			return nil
		case markerFocus:
			candidate = choice.line == match.focus.line
		case backgroundFocus:
			if len(choice.cells) == 0 {
				return nil
			}
			first := choice.cells[0]
			cells := view.Screen.Cells[first.row]
			counts := make(map[screen.Color]int)
			var majority *screen.Color
			for _, cell := range cells {
				counts[cell.Background]++
				if counts[cell.Background] > len(cells)/2 {
					color := cell.Background
					majority = &color
					break
				}
			}
			if majority == nil {
				return nil
			}
			color := cells[first.col].Background
			for _, at := range choice.cells {
				if view.Screen.Cells[at.row][at.col].Background != color {
					return nil
				}
			}
			candidate = color != *majority
		}
		if candidate {
			if focused != nil {
				return nil
			}
			id := choice.id
			focused = &id
		}
	}
	return focused
}

func (spec editorSpec) emptyMatches(view View, backend string) []nativeMatch {
	lines := newScreenLines(view, 0)
	rule := bounds{screen: spec.screen, start: spec.prompt, end: spec.prompt, maxRows: 1}
	if spec.footer != nil {
		rule.end, rule.maxRows = spec.footer, spec.footerRows
	}
	var matches []nativeMatch
	for _, kind := range []struct {
		name    string
		pattern *regexp.Regexp
		cursor  cursorRule
		style   func(screen.Cell) bool
	}{{"idle", spec.idle, spec.idleCursor, nil}, {"suggestion", spec.prompt, cursorAfterPrompt, spec.suggestion}} {
		rule.cursor = kind.cursor
		regions := lines.candidates(rule, false, kind.style)
		if !cursorFree(view) && len(regions) != 1 {
			continue
		}
		for i := len(regions) - 1; i >= 0; i-- {
			region := regions[i]
			if region.line(kind.pattern) != nil {
				match := newNativeMatch(backend+"-"+kind.name+"-composer", 50, composerEmpty, region)
				match.composerBottom = &region.bounds.bottom
				matches = append(matches, *match)
				break
			}
		}
	}
	return matches
}

func InspectComposer(backend string, view View, ctx ComposerContext) (ComposerInspection, error) {
	return inspectComposer(backend, view, ctx, nil)
}

// CompareNotification checks the composer after staging and before submission. The complete outcome establishes equality.
func CompareNotification(backend string, view View, source, literal string) (string, error) {
	ctx := ComposerContext{Source: source, Phase: "pre_submit", Operation: "prompt", FitCols: view.Screen.Cols}
	inspection, err := inspectComposer(backend, view, ctx, &notificationCheck{literal: literal})
	return inspection.Comparison, err
}

func NotificationFits(backend string, view View, source, literal string) (bool, error) {
	ctx := ComposerContext{Source: source, Phase: "admission", Operation: "prompt", FitCols: min(view.PaintedCols, view.Screen.Cols)}
	inspection, err := inspectComposer(backend, view, ctx, &notificationCheck{literal: literal, admission: true})
	observation := inspection.Observation
	return inspection.Fits && inspection.Guard == "clear" && observation.Kind == composerEmpty &&
		observation.MatchEvidence == "complete" && observation.VerifiedNoninteraction, err
}

type notificationCheck struct {
	literal   string
	admission bool
}

func inspectComposer(backend string, view View, ctx ComposerContext, notification *notificationCheck) (ComposerInspection, error) {
	spec, err := checkedEditor(backend, view)
	if err != nil {
		return ComposerInspection{}, err
	}
	if ctx.Source != "member" && ctx.Source != "director" || ctx.Phase != "admission" && ctx.Phase != "pre_submit" ||
		ctx.Operation != "prompt" && ctx.Operation != "exec" || ctx.FitCols == 0 {
		return ComposerInspection{}, fmt.Errorf("invalid composer context")
	}
	observed, interaction := reduceMatches(view, spec.interactions(view))
	result := ComposerInspection{Observation: observed, Guard: "clear", Comparison: "unreadable", Fits: true}
	if observed.Kind != "unknown" || observed.MatchEvidence == "conflicting" {
		result.Guard = "interaction"
	}
	if view.PaintedCols < 2 {
		return result, nil
	}
	r := newDirectorRows(view)
	menu, candidates := r.backendEditors(backend, spec, result.Guard == "clear")
	if menu && result.Guard == "clear" {
		result.Guard = "menu"
	}
	if result.Guard == "clear" {
		candidates = slices.DeleteFunc(candidates, func(e editorCandidate) bool { return !r.cursorInside(e.editable) })
	}
	candidates = slices.Compact(candidates)
	if len(candidates) != 1 {
		return result, nil
	}
	edit := candidates[0]
	if backend == "claude" && r.claudeCompetingPrompt(edit.editable, edit.clipped) {
		return result, nil
	}
	return r.inspectEditor(backend, spec, ctx, result, edit, interaction, menu, notification), nil
}

func (r *directorRows) backendEditors(backend string, spec editorSpec, checkPartial bool) (bool, []editorCandidate) {
	switch backend {
	case "claude":
		return r.claudeMenu(), r.claudeEditors(spec.maxRows)
	case "codex":
		return r.codexMenu(checkPartial), r.codexEditors(spec.maxRows)
	case "opencode":
		return r.opencodeMenu(), r.opencodeEditors(spec.maxRows)
	default:
		panic("unregistered detector backend")
	}
}

func (r *directorRows) inspectEditor(backend string, spec editorSpec, ctx ComposerContext, result ComposerInspection, edit editorCandidate, interaction regionBounds, menu bool, notification *notificationCheck) ComposerInspection {
	top, bottom := edit.editable.top, edit.editable.bottom
	result.Clipped = edit.clipped
	result.Scrolled = edit.clipped && backend == "claude"
	if backend == "codex" {
		for row := top; row < bottom; row++ {
			result.Scrolled = result.Scrolled || r.scrollArrow(row) != ""
		}
	}
	oneRow := bottom-top == 1
	bare := oneRow && r.at(top) == map[string]string{"claude": "❯\u00a0", "codex": "›", "opencode": "┃"}[backend]
	s := r.view.Screen
	disjoint := !menu && result.Guard == "interaction" && result.Observation.MatchEvidence == "complete" &&
		result.Observation.Kind != permissionContinuation && (interaction.bottom < top || interaction.top > bottom)
	atPrompt := !r.view.CursorKnown || s.CursorRow == top && s.CursorCol == 2 || disjoint && interaction.contains(s.CursorRow)
	completeChat := !result.Clipped && !result.Scrolled && edit.mode == chatMode
	clear := result.Guard == "clear" || disjoint
	distinctSpaces := oneRow && r.distinctTrailingSpaces(top, backend)
	missingPadding := bare && backend == "opencode" && !r.opencodeEmptyPadding(top)
	bareClear := clear && bare && completeChat && atPrompt && !missingPadding && !distinctSpaces
	suggestion := clear && completeChat && atPrompt && oneRow && !distinctSpaces && (r.emptyPlaceholder(top, spec.suggestion) ||
		backend == "opencode" && bottom+1 < s.Rows && r.opencodePlaceholder(top, bottom+1))
	var idle *Observation
	if bareClear || suggestion {
		obs, region := reduceMatches(r.view, spec.emptyMatches(r.view, backend))
		if obs.Kind == composerEmpty && obs.MatchEvidence == "complete" && region.contains(top) {
			idle = &obs
		}
	}
	empty := bareClear && (backend == "opencode" || backend == "codex" && ctx.Source == "member" && idle != nil ||
		backend == "claude" && r.claudeBareEditorEmpty(top, min(bottom+1, s.Rows), s.Rows))
	draft := !suggestion && !empty && (!bare || !atPrompt || distinctSpaces)
	comparingShell := ctx.Source == "member" && ctx.Phase == "pre_submit" && ctx.Operation == "exec" && ctx.ExpectedChunks != nil
	if result.Guard == "clear" {
		if edit.mode == shellMode && !comparingShell {
			result.Guard = "mode"
		}
		if result.Guard == "clear" && backend == "codex" && !draft {
			for row := bottom + 1; row < s.Rows; row++ {
				if recognized, valid := r.codexQueueHint(row); recognized && valid {
					result.Guard = "queue"
					break
				}
			}
		}
	}
	occupancy := "unknown"
	switch {
	case suggestion:
		occupancy = "suggestion"
	case empty:
		occupancy = "empty"
	case draft:
		occupancy = "draft"
	}
	result.Submission = ComposerSubmissionEvidence{
		Occupancy: occupancy, Layout: edit.layout, EditableTop: top, EditableBottom: bottom,
		StructuralBare: bareClear && (result.Guard == "clear" || disjoint), DisjointInteraction: disjoint,
	}
	if ctx.ExpectedChunks != nil {
		result.Fits = r.literalFits(backend, ctx, edit, false)
		if draft && (edit.mode == chatMode || comparingShell) {
			if text := r.formattedText(backend, spec, edit, result.Scrolled, false); text != nil {
				result.Comparison = text.Compare(ctx.ExpectedChunks)
			}
		}
	}
	if notification != nil {
		qualified := r.notificationEditor(backend, spec, edit, result.Guard)
		if notification.admission {
			ctx.ExpectedChunks = []string{notification.literal}
			result.Fits = qualified && completeChat && r.literalFits(backend, ctx, edit, true)
		} else if draft && qualified {
			if text := r.formattedText(backend, spec, edit, result.Scrolled, true); text != nil {
				result.Comparison = text.Compare([]string{notification.literal})
			}
		}
	}
	if result.Guard == "clear" {
		switch {
		case empty || suggestion:
			if idle != nil {
				result.Observation = *idle
			} else {
				result.Observation.RuleID = backend + "-composer-text"
			}
			result.Observation.Kind, result.Observation.MatchEvidence = composerEmpty, "complete"
			result.Observation.VerifiedNoninteraction = true
		case draft:
			result.Observation.Kind, result.Observation.RuleID = composerTextKind, backend+"-composer-text"
			result.Observation.MatchEvidence = "complete"
			if result.Clipped || result.Scrolled {
				result.Observation.MatchEvidence = "absent"
			}
			result.Observation.VerifiedNoninteraction = completeChat
		}
	}
	return result
}

func (r *directorRows) notificationEditor(backend string, spec editorSpec, edit editorCandidate, guard string) bool {
	screen := r.view.Screen
	if (guard != "clear" && guard != "queue") || edit.mode != chatMode || !r.view.CursorKnown ||
		!r.cursorInside(edit.editable) || screen.Rows < spec.minRows || screen.Cols < spec.minCols {
		return false
	}
	switch backend {
	case "codex":
		if !r.codexPrompt(edit.editable.top) {
			return false
		}
		for row := edit.editable.top; row < edit.editable.bottom; row++ {
			if r.scrollArrow(row) == "↑" {
				return false
			}
		}
		return true
	case "claude":
		return !edit.clipped
	case "opencode":
		return edit.editable.bottom-edit.editable.top <= 5
	default:
		panic("unregistered detector backend")
	}
}

func (r *directorRows) literalFits(backend string, ctx ComposerContext, edit editorCandidate, notification bool) bool {
	rows := int(r.view.Screen.Rows)
	literal := strings.Join(ctx.ExpectedChunks, "")
	cols := int(ctx.FitCols)
	var available int
	switch backend {
	case "claude":
		cols -= 5
		if rows >= 9 {
			reserved := 8
			if rows >= 12 {
				reserved = 4
			}
			extra := max(0, int(r.claudeReservedRowsFor(edit.editable, ctx.Source))-reserved)
			available = max(0, min(max(3, rows/2-5), rows-reserved)-extra)
		}
	case "opencode":
		cols -= 4
		available = min(6, max(0, rows-3))
		if notification {
			available = min(available, 5)
		}
	case "codex":
		cols -= 3
		var window int
		for _, step := range [][2]int{{5, 3}, {6, 4}, {7, 5}, {8, 6}, {14, 7}, {15, 8}, {18, 10}, {21, rows}} {
			if rows < step[0] {
				break
			}
			window = step[1]
		}
		available = min(window, codexVisibleRowsCap(r.view.Screen.Rows), max(0, rows-2))
	default:
		panic("unregistered detector backend")
	}
	return cols > 0 && wordWrappedRows(literal, cols) <= available
}

func wordWrappedRows(literal string, width int) int {
	rows := 0
	for _, line := range strings.Split(literal, "\n") {
		rows++
		used := 0
		fill := func(columns int) {
			if used > 0 && used+columns > width {
				rows++
				used = 0
			}
			used += columns
		}
		body := strings.TrimLeft(line, " ")
		for range len(line) - len(body) {
			fill(1)
		}
		for i, word := range strings.Split(body, " ") {
			columns := 0
			for _, scalar := range word {
				columns += textColumns.RuneWidth(scalar)
			}
			space := 0
			if i > 0 && used > 0 {
				space = 1
			}
			if used > 0 && used+space+columns <= width {
				used += space + columns
				continue
			}
			if used > 0 {
				rows++
				used = 0
			}
			if columns <= width {
				used = columns
			} else {
				for _, scalar := range word {
					fill(textColumns.RuneWidth(scalar))
				}
			}
		}
	}
	return rows
}
