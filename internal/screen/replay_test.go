package screen

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"
)

type screenOperation struct {
	command string
	input   string
	rows    uint16
	cols    uint16
}

func feed(input string) screenOperation {
	return screenOperation{command: "feed", input: input}
}

func resize(rows, cols uint16) screenOperation {
	return screenOperation{command: "resize", rows: rows, cols: cols}
}

func TestScreenReplay(t *testing.T) {
	cases := []struct {
		name       string
		rows, cols uint16
		operations []screenOperation
		check      func(*testing.T, Snapshot, []string, []int)
	}{
		{
			name: "fragmented UTF-8 and CSI", rows: 3, cols: 12,
			operations: []screenOperation{
				feed("\x1b[2;"), feed("3H\xe7"), feed("\x95\x8ce\xcc"), feed("\x81 \xe2\x9c"), feed("\x93"),
			},
			check: func(t *testing.T, frame Snapshot, _ []string, _ []int) {
				if frame.CursorRow != 1 || frame.CursorCol != 7 ||
					frame.Cells[1][2].Contents != "界" || !frame.Cells[1][2].Wide ||
					!frame.Cells[1][3].WideContinuation || frame.Cells[1][4].Contents != "e\u0301" ||
					frame.Cells[1][6].Contents != "✓" {
					t.Fatalf("fragmented text or cursor differs: %+v", frame)
				}
			},
		},
		{
			name: "heart emoji promotion with fragmented VS16", rows: 2, cols: 6,
			operations: []screenOperation{
				feed("A\u2764"), feed("\xef\xb8"), feed("\x8f"), feed("B"),
			},
			check: func(t *testing.T, frame Snapshot, _ []string, _ []int) {
				row := frame.Cells[0]
				if frame.CursorRow != 0 || frame.CursorCol != 4 ||
					row[1].Contents != "\u2764\ufe0f" || !row[1].Wide ||
					!row[2].WideContinuation || row[3].Contents != "B" {
					t.Errorf("cursor = (%d, %d), cells = %+v; want wide heart, continuation, and B at columns 1–3", frame.CursorRow, frame.CursorCol, row[1:4])
				}
			},
		},
		{
			name: "heart emoji promotion at bottom right", rows: 2, cols: 4,
			operations: []screenOperation{feed("xx\n\rABC\u2764\ufe0f")},
			check: func(t *testing.T, frame Snapshot, _ []string, _ []int) {
				last := frame.Cells[0][3]
				below := frame.Cells[1][0]
				if frame.Contents != "ABC\u2764\ufe0f" || frame.CursorRow != 1 || frame.CursorCol != 2 ||
					last.Contents != "\u2764\ufe0f" || !last.Wide || frame.Wrapped[0] || below != (Cell{}) {
					t.Errorf("bottom-right promotion differs: cursor (%d, %d), text %q, edge %+v, below %+v, wrapped %v",
						frame.CursorRow, frame.CursorCol, frame.Contents, last, below, frame.Wrapped[0])
				}
			},
		},
		{
			name: "wide-cell insert and indexed styles", rows: 2, cols: 6,
			operations: []screenOperation{
				feed("\x1b[1;3;4;7;31;44m界\x1b[0;32mZ"),
				feed("\x1b[0;2;35;46m\x1b[1;2H\x1b[1"), feed("@\x1b[1;5H!"),
			},
			check: checkWideEdit("   Z!", 3),
		},
		{
			name: "wide-cell delete and indexed styles", rows: 2, cols: 6,
			operations: []screenOperation{
				feed("\x1b[1;3;4;7;31;44m界\x1b[0;32mZ"),
				feed("\x1b[0;2;35;46m\x1b[1;2H\x1b[1"), feed("P\x1b[1;5H!"),
			},
			check: checkWideEdit(" Z  !", 1),
		},
		{
			name: "wrap and resize", rows: 3, cols: 5,
			operations: []screenOperation{
				feed("abcde界!"), resize(2, 6), feed("\r\nrow"), resize(4, 1), resize(4, 8),
			},
			check: func(t *testing.T, frame Snapshot, _ []string, _ []int) {
				if frame.Rows != 4 || frame.Cols != 8 {
					t.Fatalf("resized grid is %dx%d, want 4x8", frame.Rows, frame.Cols)
				}
			},
		},
		{
			name: "alternate screen and synchronized output", rows: 3, cols: 10,
			operations: []screenOperation{
				feed("main\x1b[?1049h\x1b[?20"), feed("26h"),
				feed("\x1b[38;2;11;22;33;48;5;200malt\x1b[?25l\x1b[?2004h"),
				feed("\x1b[?2026l\x1b[?1049l\x1b[?25h\x1b[?2004l"),
			},
			check: func(t *testing.T, frame Snapshot, _ []string, _ []int) {
				if frame.AlternateScreen || frame.SynchronizedOutput || frame.HideCursor ||
					frame.BracketedPaste || frame.Contents != "main" {
					t.Fatalf("primary screen or private modes were not restored: %+v", frame)
				}
			},
		},
		{
			name: "synchronized output reset and fragmented raw titles", rows: 2, cols: 8,
			operations: []screenOperation{
				feed("\x1b]0;first\xff"), feed("\a\x1b]2;second\x1b"), feed("\\"),
				feed("\x1b[?2026h\x1b"), feed("c"),
			},
			check: func(t *testing.T, frame Snapshot, titles []string, _ []int) {
				if !slices.Equal(titles, []string{"first\xff", "second"}) || frame.SynchronizedOutput ||
					frame.Contents != "" {
					t.Fatalf("titles = %q, synchronized = %t, cells = %q", titles, frame.SynchronizedOutput, frame.Contents)
				}
			},
		},
		{
			name: "early stop and suffix offsets", rows: 2, cols: 8,
			operations: []screenOperation{
				{command: "stop", input: "a\rb"}, feed("\rb\x7f!"),
			},
			check: func(t *testing.T, frame Snapshot, _ []string, offsets []int) {
				if !slices.Equal(offsets, []int{1, 2, 3, 4, 5}) || frame.Contents != "b!" {
					t.Fatalf("offsets = %v, screen = %q, want offsets [1 2 3 4 5] and screen b!", offsets, frame.Contents)
				}
			},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var allTitles, pendingTitles []string
			model, err := New(tc.rows, tc.cols, func(title []byte) {
				text := string(title)
				allTitles = append(allTitles, text)
				pendingTitles = append(pendingTitles, text)
			})
			if err != nil {
				t.Fatal(err)
			}
			initial := model.Snapshot()
			var trace, commands strings.Builder
			fmt.Fprintf(&commands, "%d %d\n", tc.rows, tc.cols)
			offset := 0
			var offsets []int
			record := func(frame Snapshot, end int) {
				for _, title := range pendingTitles {
					fmt.Fprintf(&trace, "title %x\n", title)
				}
				pendingTitles = pendingTitles[:0]
				writeScreenFrame(t, &trace, frame, end)
			}
			record(initial, offset)
			for _, operation := range tc.operations {
				if operation.command == "resize" {
					fmt.Fprintf(&commands, "resize %d %d\n", operation.rows, operation.cols)
					if err := model.Resize(operation.rows, operation.cols); err != nil {
						t.Fatal(err)
					}
					record(model.Snapshot(), offset)
					continue
				}
				fmt.Fprintf(&commands, "%s %x\n", operation.command, operation.input)
				lastEnd := 0
				consumed := model.FeedObserved([]byte(operation.input), func(end int, frame Snapshot) bool {
					if end <= lastEnd || end > len(operation.input) {
						t.Fatalf("observation offset %d after %d in %d-byte input", end, lastEnd, len(operation.input))
					}
					lastEnd = end
					offsets = append(offsets, offset+end)
					record(frame, offset+end)
					return operation.command == "feed"
				})
				if consumed != lastEnd || (operation.command == "feed" && consumed != len(operation.input)) {
					t.Fatalf("consumed %d bytes of %d, last observation at %d", consumed, len(operation.input), lastEnd)
				}
				offset += consumed
			}
			tc.check(t, model.Snapshot(), allTitles, offsets)
			for _, row := range initial.Cells {
				for _, cell := range row {
					if cell != (Cell{}) {
						t.Fatalf("retained initial snapshot was mutated: %+v", cell)
					}
				}
			}
			t.Run("rust reference", func(t *testing.T) {
				compareRustScreen(t, commands.String(), trace.String())
			})
		})
	}
}

func checkWideEdit(contents string, suffixCol int) func(*testing.T, Snapshot, []string, []int) {
	return func(t *testing.T, frame Snapshot, _ []string, _ []int) {
		t.Helper()
		lead, suffix, continued := frame.Cells[0][0], frame.Cells[0][suffixCol], frame.Cells[0][4]
		if frame.Contents != contents || frame.CursorRow != 0 || frame.CursorCol != 5 ||
			lead != (Cell{Foreground: Color{Kind: ColorIndexed, Index: 1}, Background: Color{Kind: ColorIndexed, Index: 4},
				Bold: true, Italic: true, Underline: true, Inverse: true}) ||
			suffix != (Cell{Contents: "Z", Foreground: Color{Kind: ColorIndexed, Index: 2}}) ||
			continued != (Cell{Contents: "!", Foreground: Color{Kind: ColorIndexed, Index: 5},
				Background: Color{Kind: ColorIndexed, Index: 6}, Dim: true}) {
			t.Fatalf("wide-cell edit differs: %+v", frame)
		}
	}
}

func writeScreenFrame(t *testing.T, trace *strings.Builder, frame Snapshot, end int) {
	t.Helper()
	if len(frame.Cells) != int(frame.Rows) || len(frame.Wrapped) != int(frame.Rows) {
		t.Fatalf("offset %d: %d rows, %d cell rows, %d wrap flags", end, frame.Rows, len(frame.Cells), len(frame.Wrapped))
	}
	fmt.Fprintf(trace, "frame %d %d %d %d %d %t %t %t %t %x\n",
		end, frame.Rows, frame.Cols, frame.CursorRow, frame.CursorCol, frame.AlternateScreen,
		frame.BracketedPaste, frame.HideCursor, frame.SynchronizedOutput, frame.Contents)
	for row, cells := range frame.Cells {
		if len(cells) != int(frame.Cols) {
			t.Fatalf("offset %d: row %d has %d cells, want %d", end, row, len(cells), frame.Cols)
		}
		fmt.Fprintf(trace, "row %d %t", row, frame.Wrapped[row])
		for _, cell := range cells {
			fmt.Fprintf(trace, " %x:%s:%s:%s", cell.Contents, traceFlags(cell.Wide, cell.WideContinuation,
				cell.Bold, cell.Dim, cell.Italic, cell.Underline, cell.Inverse), traceColor(t, cell.Foreground), traceColor(t, cell.Background))
		}
		trace.WriteByte('\n')
	}
}

func traceFlags(flags ...bool) string {
	digits := make([]byte, len(flags))
	for i, set := range flags {
		digits[i] = '0'
		if set {
			digits[i] = '1'
		}
	}
	return string(digits)
}

func traceColor(t *testing.T, color Color) string {
	t.Helper()
	switch color.Kind {
	case ColorDefault:
		return "default"
	case ColorIndexed:
		return fmt.Sprintf("index:%d", color.Index)
	case ColorRGB:
		return fmt.Sprintf("rgb:%d:%d:%d", color.R, color.G, color.B)
	default:
		t.Fatalf("unknown screen color kind %d", color.Kind)
		return ""
	}
}

func compareRustScreen(t *testing.T, commands, actual string) {
	t.Helper()
	peer := os.Getenv("CAFLEET_RUST_SCREEN_TEST")
	if peer == "" {
		t.Skip("set CAFLEET_RUST_SCREEN_TEST to the Rust terminal libtest binary for differential replay")
	}
	if !filepath.IsAbs(peer) {
		t.Fatalf("CAFLEET_RUST_SCREEN_TEST must be absolute: %q", peer)
	}
	dir := t.TempDir()
	input := filepath.Join(dir, "operations")
	output := filepath.Join(dir, "rust-trace")
	if err := os.WriteFile(input, []byte(commands), 0o600); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, peer, "screen::tests::go_screen_peer", "--exact", "--ignored")
	cmd.Env = append(os.Environ(), "CAFLEET_SCREEN_TRACE_INPUT="+input, "CAFLEET_SCREEN_TRACE_OUTPUT="+output)
	if log, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("Rust screen replay: %v\n%s", err, log)
	}
	expected, err := os.ReadFile(output)
	if err != nil {
		t.Fatal(err)
	}
	gotLines, wantLines := strings.Split(actual, "\n"), strings.Split(string(expected), "\n")
	for i := 0; i < min(len(gotLines), len(wantLines)); i++ {
		if gotLines[i] != wantLines[i] {
			t.Fatalf("trace line %d differs\nGo:   %s\nRust: %s", i+1, gotLines[i], wantLines[i])
		}
	}
	if len(gotLines) != len(wantLines) {
		t.Fatalf("Go trace has %d lines, Rust trace has %d", len(gotLines)-1, len(wantLines)-1)
	}
}
