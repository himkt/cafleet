package terminal

import (
	"bytes"
	"strconv"
)

const (
	PasteStart = "\x1b[200~"
	PasteEnd   = "\x1b[201~"

	escape            = 0x1b
	bell              = 0x07
	csiParameterLimit = 64
	stringBodyLimit   = 4096
	x10ReportBytes    = 6
)

type InputKind uint8

const (
	InputManual InputKind = iota
	InputPaste
	InputPointer
	InputReply
)

type PasteBoundary uint8

const (
	PasteBoundaryNone PasteBoundary = iota
	PasteBoundaryStart
	PasteBoundaryEnd
)

type PastePhase uint8

const (
	PasteOutside PastePhase = iota
	PasteOpening
	PasteActive
)

type PasteState struct {
	Phase   PastePhase
	Matched int
}

type ResolvedInput struct {
	Bytes      []byte
	Kind       InputKind
	MotionOnly bool
}

type InputUpdate struct {
	Resolved *ResolvedInput
	Boundary PasteBoundary
}

type inputState uint8

const (
	inputGround inputState = iota
	inputEscape
	inputCSI
	inputCSIIntermediate
	inputX10
	inputStringBody
	inputStringEscape
)

type InputClassifier struct {
	buffer         [2 + stringBodyLimit + 2]byte
	length         int
	state          inputState
	paste          PasteState
	closingMatched int
	resolved       ResolvedInput
}

// Push consumes one byte. The resolved value and its bytes are valid until the next Push or Flush.
func (input *InputClassifier) Push(next byte) InputUpdate {
	inPaste := input.paste.Phase == PasteActive
	boundary := input.advancePaste(next)
	switch input.state {
	case inputGround:
		input.length = 0
	case inputEscape:
		input.buffer[0] = escape
		input.length = 1
	}
	input.buffer[input.length] = next
	input.length++

	if inPaste {
		return InputUpdate{Resolved: input.resolve(InputPaste), Boundary: boundary}
	}
	return InputUpdate{Resolved: input.pushProtocol(next), Boundary: boundary}
}

// Flush releases a pending protocol prefix as manual bytes and preserves paste tracking.
func (input *InputClassifier) Flush() []byte {
	switch input.state {
	case inputGround:
		return nil
	case inputEscape:
		input.buffer[0] = escape
		input.length = 1
	}
	input.state = inputGround
	return input.buffer[:input.length:input.length]
}

func (input *InputClassifier) HasPendingPrefix() bool {
	return input.state != inputGround
}

func (input *InputClassifier) PasteState() PasteState {
	return input.paste
}

func (input *InputClassifier) advancePaste(next byte) PasteBoundary {
	if input.paste.Phase == PasteActive {
		input.closingMatched = matchInputDelimiter(PasteEnd, input.closingMatched, next)
		if input.closingMatched == len(PasteEnd) {
			input.closingMatched = 0
			input.paste = PasteState{Phase: PasteOutside}
			return PasteBoundaryEnd
		}
		return PasteBoundaryNone
	}

	matched := matchInputDelimiter(PasteStart, input.paste.Matched, next)
	switch matched {
	case 0:
		input.paste = PasteState{Phase: PasteOutside}
	case len(PasteStart):
		input.paste = PasteState{Phase: PasteActive}
		return PasteBoundaryStart
	default:
		input.paste = PasteState{Phase: PasteOpening, Matched: matched}
	}
	return PasteBoundaryNone
}

func matchInputDelimiter(delimiter string, matched int, next byte) int {
	switch next {
	case delimiter[matched]:
		return matched + 1
	case escape:
		return 1
	default:
		return 0
	}
}

func (input *InputClassifier) pushProtocol(next byte) *ResolvedInput {
	switch input.state {
	case inputGround:
		if next == escape {
			return input.await(inputEscape)
		}
		return input.resolve(InputManual)
	case inputEscape:
		switch next {
		case '[':
			return input.await(inputCSI)
		case ']', 'P', '_':
			return input.await(inputStringBody)
		}
	case inputCSI, inputCSIIntermediate:
		return input.pushCSI(next)
	case inputX10:
		if next >= 0x20 {
			if input.length == x10ReportBytes {
				return input.resolvePointer(buttonlessMotion(input.buffer[3] - 0x20))
			}
			return nil
		}
	case inputStringBody:
		switch {
		case next == escape:
			return input.await(inputStringEscape)
		case next == bell && input.buffer[1] == ']':
			return input.resolve(InputReply)
		case (next >= 0x20 && next <= 0x7e || next >= 0x80) && input.length <= 2+stringBodyLimit:
			return nil
		}
	case inputStringEscape:
		if next == '\\' {
			return input.resolve(InputReply)
		}
	default:
		panic("invalid input classifier state")
	}
	return input.releaseInvalidPrefix(next)
}

func (input *InputClassifier) pushCSI(next byte) *ResolvedInput {
	parameters := input.buffer[2 : input.length-1]
	switch {
	case next >= 0x40 && next <= 0x7e:
		return input.completeCSI(parameters, next)
	case len(parameters) == csiParameterLimit:
		return input.releaseInvalidPrefix(next)
	case next >= 0x30 && next <= 0x3f && input.state == inputCSI:
		return nil
	case next >= 0x20 && next <= 0x2f:
		return input.await(inputCSIIntermediate)
	default:
		return input.releaseInvalidPrefix(next)
	}
}

func (input *InputClassifier) completeCSI(parameters []byte, final byte) *ResolvedInput {
	if len(parameters) == 0 && final == 'M' {
		return input.await(inputX10)
	}
	if (final == 'M' || final == 'm') && len(parameters) > 0 && parameters[0] == '<' &&
		hasDecimalParameters(parameters[1:], 3, 3) {
		buttonEnd := bytes.IndexByte(parameters, ';')
		value, err := strconv.ParseUint(string(parameters[1:buttonEnd]), 10, 8)
		return input.resolvePointer(final == 'M' && err == nil && buttonlessMotion(byte(value)))
	}
	if isCSIReply(parameters, final) {
		return input.resolve(InputReply)
	}
	return input.resolve(InputManual)
}

func (input *InputClassifier) await(state inputState) *ResolvedInput {
	input.state = state
	return nil
}

func (input *InputClassifier) releaseInvalidPrefix(next byte) *ResolvedInput {
	if next == escape {
		input.length--
		released := input.resolve(InputManual)
		input.state = inputEscape
		return released
	}
	return input.resolve(InputManual)
}

func (input *InputClassifier) resolve(kind InputKind) *ResolvedInput {
	input.state = inputGround
	input.resolved = ResolvedInput{
		Bytes: input.buffer[:input.length:input.length],
		Kind:  kind,
	}
	return &input.resolved
}

func (input *InputClassifier) resolvePointer(motionOnly bool) *ResolvedInput {
	resolved := input.resolve(InputPointer)
	resolved.MotionOnly = motionOnly
	return resolved
}

func buttonlessMotion(code byte) bool {
	const modifiers = 4 | 8 | 16
	const motion = 32
	const noButton = 3
	return code&^modifiers == motion|noButton
}

func isCSIReply(parameters []byte, final byte) bool {
	var marker byte
	if len(parameters) > 0 && (parameters[0] == '?' || parameters[0] == '>') {
		marker = parameters[0]
		parameters = parameters[1:]
	}
	list := parameters
	var intermediates []byte
	for index, next := range parameters {
		if next >= 0x20 && next <= 0x2f {
			list, intermediates = parameters[:index], parameters[index:]
			break
		}
	}
	if len(intermediates) > 0 {
		return final == 'y' && (marker == 0 || marker == '?') &&
			string(intermediates) == "$" && hasDecimalParameters(list, 2, 2)
	}
	switch final {
	case 'R':
		return marker == 0 && hasDecimalParameters(list, 2, 2) ||
			marker == '?' && hasDecimalParameters(list, 2, 3)
	case 'n':
		return marker == 0 && (string(list) == "0" || string(list) == "3") ||
			marker == '?' && hasDecimalParameters(list, 1, 4)
	case 'c':
		return marker == '?' && hasDecimalParameters(list, 1, 32) ||
			marker == '>' && hasDecimalParameters(list, 1, 4)
	case 't':
		return marker == 0 && hasDecimalParameters(list, 1, 3)
	case 'u':
		return marker == '?' && hasDecimalParameters(list, 1, 1)
	case 'I', 'O':
		return marker == 0 && len(list) == 0
	default:
		return false
	}
}

func hasDecimalParameters(list []byte, minCount, maxCount int) bool {
	count := 1
	hasDigit := false
	for _, next := range list {
		switch {
		case next >= '0' && next <= '9':
			hasDigit = true
		case next == ';' && hasDigit:
			count++
			hasDigit = false
		default:
			return false
		}
	}
	return hasDigit && count >= minCount && count <= maxCount
}
