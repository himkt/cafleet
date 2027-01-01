package detector

import (
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/himkt/cafleet/internal/screen"
)

type recordedCorpus struct {
	Backend   string                    `json:"backend"`
	Citations map[string][]string       `json:"citations"`
	Screens   map[string]recordedScreen `json:"screens"`
}

type recordedScreen struct {
	Rows            uint16                     `json:"rows"`
	Cols            uint16                     `json:"cols"`
	PaintedCols     *uint16                    `json:"painted_cols"`
	CursorRow       *uint16                    `json:"cursor_row"`
	CursorCol       *uint16                    `json:"cursor_col"`
	AlternateScreen *bool                      `json:"alternate_screen"`
	Lines           []string                   `json:"lines"`
	Backgrounds     []recordedRun              `json:"cell_backgrounds"`
	Styles          []recordedRun              `json:"cell_styles"`
	Composer        []recordedComposer         `json:"composer_evidence"`
	Expected        map[string]json.RawMessage `json:"expected_observation"`
}

type recordedRun struct {
	Row        uint16         `json:"row"`
	Start      uint16         `json:"start_col"`
	End        uint16         `json:"end_col"`
	Background *recordedColor `json:"bg"`
	Foreground *recordedColor `json:"foreground"`
	Bold       bool           `json:"bold"`
	Faint      bool           `json:"faint"`
	Inverse    bool           `json:"inverse"`
}

type recordedColor struct {
	Kind  string `json:"kind"`
	Index uint8  `json:"index"`
	R     uint8  `json:"r"`
	G     uint8  `json:"g"`
	B     uint8  `json:"b"`
}

type recordedComposer struct {
	Kind        string          `json:"kind"`
	Operation   string          `json:"operation"`
	Multiplexer string          `json:"multiplexer"`
	Literal     json.RawMessage `json:"expected_literal"`
}

func TestRecordedCorpusRejectsDuplicateKeysInNestedScreens(t *testing.T) {
	for _, tc := range []struct {
		name, data, pointer string
	}{
		{"screen field", `{"screens":{"recording":{"rows":9,"rows":12}}}`, "/screens/recording/rows"},
		{"raw observation", `{"screens":{"recording":{"expected_observation":{"chat":{"kind":"a","kind":"b"}}}}}`, "/screens/recording/expected_observation/chat/kind"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := decodeRecordedCorpus([]byte(tc.data))
			var syntax *jsontext.SyntacticError
			if !errors.Is(err, jsontext.ErrDuplicateName) || !errors.As(err, &syntax) || string(syntax.JSONPointer) != tc.pointer {
				t.Fatalf("corpus decode error = %v; want duplicate key at %s", err, tc.pointer)
			}
		})
	}
}

func decodeRecordedCorpus(data []byte) (recordedCorpus, error) {
	var corpus recordedCorpus
	err := jsonv2.Unmarshal(data, &corpus)
	return corpus, err
}

func TestRecordedScreens(t *testing.T) {
	dir := filepath.Join("..", "..", "assets", "conformance", "screens")
	files, err := filepath.Glob(filepath.Join(dir, "*.json"))
	if err != nil || len(files) == 0 {
		t.Fatalf("find recorded screen corpora in %s: %v (%d files)", dir, err, len(files))
	}
	for _, path := range files {
		t.Run(filepath.Base(path), func(t *testing.T) {
			data, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			corpus, err := decodeRecordedCorpus(data)
			if err != nil {
				t.Fatalf("decode recorded corpus %s: %v", path, err)
			}
			if corpus.Backend+".json" != filepath.Base(path) || len(corpus.Screens) == 0 {
				t.Fatalf("invalid corpus for %q (%d screens)", corpus.Backend, len(corpus.Screens))
			}
			for _, id := range slices.Sorted(maps.Keys(corpus.Screens)) {
				t.Run(id, func(t *testing.T) {
					capture := corpus.Screens[id]
					view := replayRecordedScreen(t, capture)
					text := checkRecordedObservations(t, corpus.Backend, view, capture.Expected)
					director := slices.Contains(corpus.Citations["director_pty"], id)
					checkRecordedLiterals(t, corpus.Backend, view, capture, text, director)
				})
			}
		})
	}
}

func replayRecordedScreen(t *testing.T, capture recordedScreen) View {
	t.Helper()
	paintedCols := capture.Cols
	if capture.PaintedCols != nil {
		paintedCols = *capture.PaintedCols
	}
	if capture.Rows == 0 || paintedCols == 0 || paintedCols > capture.Cols || len(capture.Lines) != int(capture.Rows) {
		t.Fatalf("invalid capture geometry: %d rows at %d columns (%d painted), %d lines",
			capture.Rows, capture.Cols, paintedCols, len(capture.Lines))
	}
	model, err := screen.New(capture.Rows, capture.Cols, nil)
	if err != nil {
		t.Fatal(err)
	}
	var paint strings.Builder
	for row, line := range capture.Lines {
		if line != "" {
			fmt.Fprintf(&paint, "\x1b[%d;1H%s", row+1, line)
		}
	}
	input := []byte(paint.String())
	if consumed := model.FeedObserved(input, nil); consumed != len(input) {
		t.Fatalf("screen paint consumed %d of %d bytes", consumed, len(input))
	}
	view := View{Screen: model.Snapshot(), PaintedCols: paintedCols}
	if capture.CursorRow != nil || capture.CursorCol != nil || capture.AlternateScreen != nil {
		if capture.CursorRow == nil || capture.CursorCol == nil || capture.AlternateScreen == nil ||
			*capture.CursorRow >= capture.Rows || *capture.CursorCol > capture.Cols {
			t.Fatal("invalid capture cursor or alternate screen state")
		}
		view.CursorKnown = true
		view.AlternateScreenKnown = true
		view.Screen.CursorRow = *capture.CursorRow
		// The fixture repositions with CUP, which clamps a pending-wrap column.
		view.Screen.CursorCol = min(*capture.CursorCol, capture.Cols-1)
		view.Screen.AlternateScreen = *capture.AlternateScreen
	}
	for _, run := range capture.Backgrounds {
		if run.Background == nil {
			t.Fatal("background run is missing its color")
		}
		color := run.Background.color(t)
		applyRecordedRun(t, &view, run, func(cell *screen.Cell) {
			cell.Background = color
		})
	}
	for _, run := range capture.Styles {
		color := run.Foreground.color(t)
		applyRecordedRun(t, &view, run, func(cell *screen.Cell) {
			cell.Foreground = color
			cell.Bold, cell.Dim, cell.Inverse = run.Bold, run.Faint, run.Inverse
		})
	}
	return view
}

func (c *recordedColor) color(t *testing.T) screen.Color {
	t.Helper()
	if c == nil {
		return screen.Color{Kind: screen.ColorDefault}
	}
	switch c.Kind {
	case "indexed":
		return screen.Color{Kind: screen.ColorIndexed, Index: c.Index}
	case "rgb":
		return screen.Color{Kind: screen.ColorRGB, R: c.R, G: c.G, B: c.B}
	default:
		t.Fatalf("unknown recorded color %q", c.Kind)
		return screen.Color{}
	}
}

func applyRecordedRun(t *testing.T, view *View, run recordedRun, apply func(*screen.Cell)) {
	t.Helper()
	if run.Row >= view.Screen.Rows || run.Start >= run.End || run.End > view.PaintedCols {
		t.Fatalf("attribute run outside painted geometry: row %d, columns %d–%d", run.Row, run.Start, run.End)
	}
	for col := run.Start; col < run.End; col++ {
		cell := &view.Screen.Cells[run.Row][col]
		if cell.WideContinuation {
			continue
		}
		if cell.Contents == "" {
			cell.Contents = " "
		}
		apply(cell)
	}
}

func checkRecordedObservations(t *testing.T, backend string, view View, expected map[string]json.RawMessage) *recordedDraft {
	t.Helper()
	observed, err := Observe(backend, view)
	if err != nil {
		t.Fatalf("observe: %v", err)
	}
	assertProjection(t, "observe", expected["observe"], observationProjection(observed))
	director, err := InspectComposer(backend, view, ComposerContext{
		Source: "director", Phase: "admission", Operation: "prompt", FitCols: view.Screen.Cols,
	})
	if err != nil {
		t.Fatalf("inspect Director composer at admission: %v", err)
	}
	assertProjection(t, "director", expected["director"], observationProjection(director.Observation))
	text, err := recordedComposerText(backend, view)
	if err != nil {
		t.Fatalf("extract composer text: %v", err)
	}
	assertProjection(t, "composer_text", expected["composer_text"], composerTextProjection(t, text))
	answers, err := MatchAnswers(backend, view, observed)
	if err != nil {
		t.Fatalf("match answers: %v", err)
	}
	projected := make(map[string]any, len(answers))
	for id, answer := range answers {
		projected[id] = map[string]any{"focused_choice_id": answer.FocusedChoiceID}
	}
	assertProjection(t, "answers", expected["answers"], projected)
	return text
}

func observationProjection(observed Observation) map[string]any {
	return map[string]any{
		"kind":                    observed.Kind,
		"rule_id":                 observed.RuleID,
		"match_evidence":          observed.MatchEvidence,
		"operation":               observed.Operation,
		"choices":                 observed.Choices,
		"verified_noninteraction": observed.VerifiedNoninteraction,
		"continues_rule_id":       observed.ContinuesRuleID,
	}
}

func composerTextProjection(t *testing.T, text *recordedDraft) any {
	t.Helper()
	if text == nil {
		return nil
	}
	segments := make([]map[string]any, 0, len(text.Segments))
	for _, segment := range text.Segments {
		switch segment.Kind {
		case "text":
			items := make([]any, 0, len(segment.Items))
			for _, item := range segment.Items {
				if item.Break {
					items = append(items, map[string]bool{"break": true})
				} else {
					items = append(items, item.Text)
				}
			}
			segments = append(segments, map[string]any{"kind": segment.Kind, "items": items})
		case "scalars":
			segments = append(segments, map[string]any{"kind": segment.Kind, "count": segment.Count})
		default:
			t.Fatalf("unknown composer segment kind %q", segment.Kind)
		}
	}
	return map[string]any{"mode_prefix": "!", "segments": segments}
}

func assertProjection(t *testing.T, entry string, expected json.RawMessage, actual any) {
	t.Helper()
	body, err := json.Marshal(actual)
	if err != nil {
		t.Fatal(err)
	}
	want := decodeRecorded[any](t, expected)
	got := decodeRecorded[any](t, body)
	if !reflect.DeepEqual(got, want) {
		t.Errorf("%s: got %s\nwant %s", entry, body, expected)
	}
}

func checkRecordedLiterals(t *testing.T, backend string, view View, capture recordedScreen, text *recordedDraft, director bool) {
	t.Helper()
	for _, record := range capture.Composer {
		if record.Kind != "unsubmitted_literal" {
			continue
		}
		literal := recordedLiteral(t, record.Literal)
		var prefix string
		switch record.Operation {
		case "prompt":
		case "exec":
			prefix = "! "
		default:
			t.Fatalf("unknown operation %q", record.Operation)
		}
		body, ok := strings.CutPrefix(literal, prefix)
		if !ok {
			t.Fatalf("%s literal is missing operation prefix %q", record.Operation, prefix)
		}
		chunks := []string{prefix, body}
		if view.CursorKnown {
			checkRecordedLiteral(t, backend, view, record, "member", "observe", chunks, capture, text)
		}
		if !view.CursorKnown || (director && record.Operation == "prompt") {
			checkRecordedLiteral(t, backend, view, record, "director", "director", chunks, capture, text)
		}
	}
}

func checkRecordedLiteral(t *testing.T, backend string, view View, record recordedComposer, source, projection string, chunks []string, capture recordedScreen, text *recordedDraft) {
	t.Helper()
	label := fmt.Sprintf("%s %s %s pre-submit", source, record.Multiplexer, record.Operation)
	inspected, err := InspectComposer(backend, view, ComposerContext{
		Source: source, Phase: "pre_submit", Operation: record.Operation,
		FitCols: view.Screen.Cols, ExpectedChunks: chunks,
	})
	if err != nil {
		t.Errorf("%s: %v", label, err)
		return
	}
	partial := !inspected.Fits || inspected.Clipped || inspected.Scrolled
	if inspected.Guard == "clear" && (inspected.Comparison == "complete" || (partial && inspected.Comparison == "partial")) {
		return
	}
	var rawComparison string
	if capture.PaintedCols == nil && inspected.Observation.Kind == "unknown" && inspected.Comparison == "unreadable" && text != nil {
		expected := decodeRecorded[struct{ Kind string }](t, capture.Expected[projection])
		if expected.Kind == "unknown" {
			rawComparison = text.Compare(chunks)
			if rawComparison == "complete" || rawComparison == "partial" {
				return
			}
		}
	}
	t.Errorf("%s: expected_literal mismatch: observation %q, guard %q, comparison %q, raw comparison %q (fits=%t clipped=%t scrolled=%t)",
		label, inspected.Observation.Kind, inspected.Guard, inspected.Comparison, rawComparison, inspected.Fits, inspected.Clipped, inspected.Scrolled)
}

func recordedLiteral(t *testing.T, raw json.RawMessage) string {
	t.Helper()
	var literal *string
	if err := json.Unmarshal(raw, &literal); err == nil && literal != nil {
		return *literal
	}
	repeated := decodeRecorded[struct {
		Prefix *string `json:"prefix"`
		Repeat string  `json:"repeat"`
		Count  int     `json:"count"`
	}](t, raw)
	if repeated.Prefix == nil || strings.TrimSpace(repeated.Repeat) == "" || repeated.Count <= 0 {
		t.Fatal("invalid repeated expected_literal")
	}
	return *repeated.Prefix + strings.Repeat(repeated.Repeat, repeated.Count)
}

func decodeRecorded[T any](t *testing.T, data []byte) T {
	t.Helper()
	var value T
	if err := json.Unmarshal(data, &value); err != nil {
		t.Fatalf("decode recorded JSON: %v", err)
	}
	return value
}

type recordedDraft struct {
	Segments                          []Segment
	clipped, scrolled, explicitScroll bool
}

func (text *recordedDraft) Compare(chunks []string) string {
	literal := []rune(strings.Join(chunks, ""))
	positions := map[int]bool{0: true}
	if len(literal) > 0 && literal[0] == '!' {
		positions[1] = true
	}
	if !text.explicitScroll && text.ends(literal, maps.Clone(positions))[len(literal)] {
		return "complete"
	}
	if text.scrolled {
		for i := 1; i <= len(literal); i++ {
			positions[i] = true
		}
	}
	if (text.clipped || text.scrolled) && len(text.ends(literal, positions)) > 0 {
		return "partial"
	}
	return "contradicts"
}

func (text *recordedDraft) ends(literal []rune, positions map[int]bool) map[int]bool {
	for _, segment := range text.Segments {
		if segment.Kind == "scalars" {
			positions = advanceScalars(positions, len(literal), segment.Count)
			continue
		}
		for _, item := range segment.Items {
			if !item.Break {
				positions = advanceText(positions, literal, item, false)
				continue
			}
			for pos := range positions {
				for at := pos; at < len(literal) && literal[at] == ' '; at++ {
					positions[at+1] = true
				}
			}
		}
	}
	return positions
}

func recordedComposerText(backend string, view View) (*recordedDraft, error) {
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
	scrolled := marked || backend == "opencode" && count >= min(6, max(0, int(view.Screen.Rows)-3))
	return &recordedDraft{Segments: segments, clipped: bottom == view.Screen.Rows, scrolled: scrolled, explicitScroll: marked}, nil
}
