package terminal

import (
	"strings"
	"testing"
)

func TestInputClassifierResolvesCompleteRuns(t *testing.T) {
	var input InputClassifier
	for _, test := range []struct {
		name       string
		bytes      string
		kind       InputKind
		motionOnly bool
	}{
		{"ordinary key", "a", InputManual, false},
		{"Alt key", "\x1ba", InputManual, false},
		{"modified F3 resembles cursor reply", "\x1b[1;5R", InputReply, false},
		{"private cursor", "\x1b[?24;80;1R", InputReply, false},
		{"device ready", "\x1b[0n", InputReply, false},
		{"device malfunction", "\x1b[3n", InputReply, false},
		{"private status", "\x1b[?997;1n", InputReply, false},
		{"secondary attributes", "\x1b[>1;10;0c", InputReply, false},
		{"mode", "\x1b[4;2$y", InputReply, false},
		{"private mode", "\x1b[?1004;1$y", InputReply, false},
		{"window", "\x1b[8;24;80t", InputReply, false},
		{"keyboard flags", "\x1b[?31u", InputReply, false},
		{"focus in", "\x1b[I", InputReply, false},
		{"focus out", "\x1b[O", InputReply, false},
		{"OSC bell with high byte", "\x1b]2;\x80\x07", InputReply, false},
		{"DCS", "\x1bP>|XTerm(380)\x1b\\", InputReply, false},
		{"APC", "\x1b_Gi=31;OK\x1b\\", InputReply, false},
		{"wrong marker", "\x1b[>1;2R", InputManual, false},
		{"extra field", "\x1b[8;24;80;1t", InputManual, false},
		{"empty field", "\x1b[;24R", InputManual, false},
		{"unexpected intermediate", "\x1b[1;2 R", InputManual, false},
		{"invalid status", "\x1b[1n", InputManual, false},
		{"DCS bell", "\x1bP1$r\x07", InputManual, false},
		{"invalid string terminator", "\x1b]1\x1ba", InputManual, false},
		{"keyboard event", "\x1b[97u", InputManual, false},
		{"arrow", "\x1b[A", InputManual, false},
		{"C1", "\x9b", InputManual, false},
		{"CSI control", "\x1b[1\r", InputManual, false},
		{"parameter after intermediate", "\x1b[1$2", InputManual, false},
		{"X10 bounds", "\x1b[M \x80\xff", InputPointer, false},
		{"X10 motion", "\x1b[M_AA", InputPointer, true},
		{"X10 control", "\x1b[M !\x1f", InputManual, false},
		{"SGR motion with modifiers", "\x1b[<63;10;20M", InputPointer, true},
		{"SGR motion with button", "\x1b[<32;10;20M", InputPointer, false},
		{"SGR release", "\x1b[<63;10;20m", InputPointer, false},
		{"oversized SGR code", "\x1b[<291;10;20M", InputPointer, false},
		{"missing SGR coordinate", "\x1b[<0;10M", InputManual, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			assertInputRun(t, &input, test.bytes, test.kind, test.motionOnly)
		})
	}
}

func TestInputClassifierRestartsAtInvalidEscape(t *testing.T) {
	for _, prefix := range []string{"\x1b", "\x1b[1;", "\x1b[M A", "\x1b]text\x1b"} {
		t.Run(prefix, func(t *testing.T) {
			var input InputClassifier
			assertInputPending(t, &input, prefix)
			assertInputUpdate(t, &input, '\x1b', prefix, InputManual, false, PasteBoundaryNone, true)
			assertInputPending(t, &input, "[")
			assertInputUpdate(t, &input, 'I', "\x1b[I", InputReply, false, PasteBoundaryNone, false)
		})
	}
}

func TestInputClassifierReleasesAtPrefixLimits(t *testing.T) {
	var input InputClassifier
	csi := "\x1b[?" + strings.Repeat("1;", 31) + "1"
	osc := "\x1b]" + strings.Repeat("x", 4096)
	for _, test := range []struct {
		name  string
		bytes string
		kind  InputKind
	}{
		{"64 CSI parameter bytes", csi + "c", InputReply},
		{"65 CSI parameter bytes", csi + "1", InputManual},
		{"4096 OSC body bytes", osc + "\x1b\\", InputReply},
		{"4097 OSC body bytes", osc + "x", InputManual},
	} {
		t.Run(test.name, func(t *testing.T) {
			assertInputRun(t, &input, test.bytes, test.kind, false)
		})
	}
}

func TestInputClassifierFlushesPendingRuns(t *testing.T) {
	for _, prefix := range []string{"\x1b", "\x1b[1;", "\x1b[M A", "\x1bPtext", "\x1b]text\x1b"} {
		t.Run(prefix, func(t *testing.T) {
			var input InputClassifier
			assertInputPending(t, &input, prefix)
			assertInputFlush(t, &input, prefix)
			assertInputFlush(t, &input, "")
			assertInputRun(t, &input, "x", InputManual, false)
		})
	}
}

func TestInputClassifierPasteDelimiters(t *testing.T) {
	if PasteStart != "\x1b[200~" || PasteEnd != "\x1b[201~" {
		t.Fatalf("paste delimiters = %q, %q", PasteStart, PasteEnd)
	}
	for _, test := range []struct {
		name         string
		flushedBytes int
	}{
		{"unbroken opener", 0},
		{"flushed opener", 4},
	} {
		t.Run(test.name, func(t *testing.T) {
			var input InputClassifier
			assertInputPasteState(t, &input, PasteOutside, 0)
			for index := 0; index < len(PasteStart)-1; index++ {
				byteAt := PasteStart[index]
				if test.flushedBytes == 0 || index < test.flushedBytes {
					assertInputPending(t, &input, PasteStart[index:index+1])
				} else {
					assertInputUpdate(t, &input, byteAt, PasteStart[index:index+1], InputManual, false, PasteBoundaryNone, false)
				}
				assertInputPasteState(t, &input, PasteOpening, index+1)
				if index+1 == test.flushedBytes {
					assertInputFlush(t, &input, PasteStart[:test.flushedBytes])
					assertInputPasteState(t, &input, PasteOpening, test.flushedBytes)
					assertInputFlush(t, &input, "")
				}
			}
			openingRun := PasteStart
			if test.flushedBytes != 0 {
				openingRun = "~"
			}
			assertInputUpdate(t, &input, '~', openingRun, InputManual, false, PasteBoundaryStart, false)
			assertInputPasteState(t, &input, PasteActive, 0)

			body := "\x1b[I\x1b[200~\x1b[201x\xc3\xa9\x1b"
			for index := range len(body) {
				assertInputUpdate(t, &input, body[index], body[index:index+1], InputPaste, false, PasteBoundaryNone, false)
				assertInputPasteState(t, &input, PasteActive, 0)
			}
			for index := range len(PasteEnd) - 1 {
				assertInputUpdate(t, &input, PasteEnd[index], PasteEnd[index:index+1], InputPaste, false, PasteBoundaryNone, false)
				assertInputPasteState(t, &input, PasteActive, 0)
			}
			assertInputFlush(t, &input, "")
			assertInputPasteState(t, &input, PasteActive, 0)
			assertInputUpdate(t, &input, '~', "~", InputPaste, false, PasteBoundaryEnd, false)
			assertInputPasteState(t, &input, PasteOutside, 0)
			assertInputRun(t, &input, "\x1b[I", InputReply, false)
		})
	}
}

func assertInputRun(t *testing.T, input *InputClassifier, run string, kind InputKind, motionOnly bool) {
	t.Helper()
	last := len(run) - 1
	assertInputPending(t, input, run[:last])
	assertInputUpdate(t, input, run[last], run, kind, motionOnly, PasteBoundaryNone, false)
}

func assertInputPending(t *testing.T, input *InputClassifier, prefix string) {
	t.Helper()
	for index := range len(prefix) {
		assertInputUpdate(t, input, prefix[index], "", InputManual, false, PasteBoundaryNone, true)
	}
}

func assertInputUpdate(t *testing.T, input *InputClassifier, next byte, wantBytes string, kind InputKind, motionOnly bool, boundary PasteBoundary, pending bool) {
	t.Helper()
	update := input.Push(next)
	if update.Boundary != boundary {
		t.Fatalf("push %#02x reported boundary %v, want %v", next, update.Boundary, boundary)
	}
	if input.HasPendingPrefix() != pending {
		t.Fatalf("push %#02x left pending prefix = %t, want %t", next, input.HasPendingPrefix(), pending)
	}
	if wantBytes == "" {
		if update.Resolved != nil {
			t.Fatalf("push %#02x resolved %q while awaiting the rest of the prefix", next, update.Resolved.Bytes)
		}
		return
	}
	if update.Resolved == nil {
		t.Fatalf("push %#02x left %q unresolved", next, wantBytes)
	}
	got := update.Resolved
	if string(got.Bytes) != wantBytes || got.Kind != kind || got.MotionOnly != motionOnly {
		t.Fatalf("push %#02x resolved (%q, %v, %t), want (%q, %v, %t)", next, got.Bytes, got.Kind, got.MotionOnly, wantBytes, kind, motionOnly)
	}
}

func assertInputFlush(t *testing.T, input *InputClassifier, want string) {
	t.Helper()
	if got := input.Flush(); string(got) != want || (want == "" && got != nil) {
		t.Fatalf("flush returned %q (%#v), want %q", got, got, want)
	}
	if input.HasPendingPrefix() {
		t.Fatal("flush left a pending prefix")
	}
}

func assertInputPasteState(t *testing.T, input *InputClassifier, phase PastePhase, matched int) {
	t.Helper()
	want := PasteState{Phase: phase, Matched: matched}
	if got := input.PasteState(); got != want {
		t.Fatalf("paste state = %+v, want %+v", got, want)
	}
}
