package terminal

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestInputClassifierParity(t *testing.T) {
	peer := os.Getenv("CAFLEET_RUST_SCREEN_TEST")
	if peer == "" {
		t.Skip("set CAFLEET_RUST_SCREEN_TEST to the Rust terminal libtest binary for differential replay")
	}
	if !filepath.IsAbs(peer) {
		t.Fatalf("CAFLEET_RUST_SCREEN_TEST must be absolute: %q", peer)
	}
	for _, stream := range []struct {
		name   string
		chunks []string
	}{
		{"manual input and fragmented replies", []string{
			"k\xc3", "\xa9\x1b", "[A\x1b[?24;", "80;1R\x1b[1;", "\x1b[I\x1b]2;ti", "tle\a", "\x1bP>|X", "\x1b", "\\\x1b]partial", "", "x",
		}},
		{"paste opener and closer across flushes", []string{
			"\x1b[20", "", "", "0~\xc3", "\xa9\x1b[?31u\x1b[200~\x1b[201x", "\x1b[20", "", "1~\x1b[", "O",
		}},
		{"pointer motion, buttons and malformed reports", []string{
			"\x1b[M_", "AA\x1b[M ", "\x80\xff\x1b[<63;", "10;20M\x1b[<32;10;", "20M\x1b[<63;10;20m",
			"\x1b[M !\x1f\x1b[<0;10M\x1b[M A", "", "\x1b[0n",
		}},
		{"trailing escape and protocol recovery", []string{
			"\x1b]unterminated\x1b", "\x1b[8;24;80t\x1b", "", "", "[?31u\x1b[", "", "\x1b[4;2$", "y",
		}},
	} {
		t.Run(stream.name, func(t *testing.T) {
			operations, goTrace := replayGoInput(t, stream.chunks)
			rustTrace := replayRustInput(t, peer, operations)
			got, want := strings.Split(goTrace, "\n"), strings.Split(rustTrace, "\n")
			for i := 0; i < min(len(got), len(want)); i++ {
				if got[i] != want[i] {
					t.Fatalf("input operation %d differs\nGo:   %s\nRust: %s", i+1, got[i], want[i])
				}
			}
			if len(got) != len(want) {
				t.Fatalf("Go trace has %d observations, Rust trace has %d", len(got)-1, len(want)-1)
			}
		})
	}
}

func replayGoInput(t *testing.T, chunks []string) ([]byte, string) {
	t.Helper()
	var input InputClassifier
	var operations []byte
	var trace strings.Builder
	recordState := func() {
		state := input.PasteState()
		phase := inputTraceName(t, int(state.Phase), []string{
			PasteOutside: "outside", PasteOpening: "opening", PasteActive: "active",
		})
		fmt.Fprintf(&trace, " %t %s %d\n", input.HasPendingPrefix(), phase, state.Matched)
	}
	for _, chunk := range chunks {
		if chunk == "" {
			operations = append(operations, 'f')
			trace.WriteString("flush ")
			writeInputTraceBytes(&trace, input.Flush())
			recordState()
			continue
		}
		for index := range len(chunk) {
			value := chunk[index]
			operations = append(operations, 'p', value)
			update := input.Push(value)
			boundary := inputTraceName(t, int(update.Boundary), []string{
				PasteBoundaryNone: "none", PasteBoundaryStart: "start", PasteBoundaryEnd: "end",
			})
			fmt.Fprintf(&trace, "push %02x %s ", value, boundary)
			if resolved := update.Resolved; resolved != nil {
				kind := inputTraceName(t, int(resolved.Kind), []string{
					InputManual: "manual", InputPaste: "paste", InputPointer: "pointer", InputReply: "reply",
				})
				fmt.Fprintf(&trace, "%s %t ", kind, resolved.MotionOnly)
				writeInputTraceBytes(&trace, resolved.Bytes)
			} else {
				trace.WriteString("unresolved")
			}
			recordState()
		}
	}
	return operations, trace.String()
}

func inputTraceName(t *testing.T, value int, names []string) string {
	t.Helper()
	if value < 0 || value >= len(names) || names[value] == "" {
		t.Fatalf("unknown input trace value %d for %v", value, names)
	}
	return names[value]
}

func writeInputTraceBytes(trace *strings.Builder, value []byte) {
	if value == nil {
		trace.WriteString("none")
		return
	}
	fmt.Fprintf(trace, "%x", value)
}

func replayRustInput(t *testing.T, peer string, operations []byte) string {
	t.Helper()
	dir := t.TempDir()
	input, output := filepath.Join(dir, "operations"), filepath.Join(dir, "rust-trace")
	if err := os.WriteFile(input, operations, 0o600); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, peer, "input::tests::go_input_peer", "--exact", "--ignored")
	cmd.Env = append(os.Environ(), "CAFLEET_INPUT_TRACE_INPUT="+input, "CAFLEET_INPUT_TRACE_OUTPUT="+output)
	if log, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("Rust input replay: %v\n%s", err, log)
	}
	trace, err := os.ReadFile(output)
	if err != nil {
		t.Fatal(err)
	}
	return string(trace)
}
