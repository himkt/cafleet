package host

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"
	"unicode/utf8"
)

func readProcessArgv(process *ProcessInfo) ([]string, error) {
	cmdline, err := os.ReadFile(processDirectory(process.Identity.PID) + "/cmdline")
	if err != nil {
		return nil, err
	}
	if len(cmdline) == 0 {
		return []string{}, nil
	}
	cmdline = bytes.TrimSuffix(cmdline, []byte{0})
	argv := make([]string, 0, bytes.Count(cmdline, []byte{0})+1)
	for arg := range bytes.SplitSeq(cmdline, []byte{0}) {
		argv = append(argv, lossyArgument(arg))
	}
	return argv, nil
}

func lossyArgument(arg []byte) string {
	if utf8.Valid(arg) {
		return string(arg)
	}
	var text strings.Builder
	for len(arg) != 0 {
		r, size := utf8.DecodeRune(arg)
		if r == utf8.RuneError && size == 1 {
			size = malformedUTF8Width(arg)
		}
		text.WriteRune(r)
		arg = arg[size:]
	}
	return text.String()
}

func malformedUTF8Width(data []byte) int {
	// Emit one replacement character for the valid prefix of a malformed sequence.
	for length := 1; length <= min(len(data), utf8.UTFMax); length++ {
		if utf8.FullRune(data[:length]) {
			return max(1, length-1)
		}
	}
	return len(data)
}

func NestedPIDNamespace() (bool, error) {
	status, err := os.ReadFile("/proc/self/status")
	if err != nil {
		return false, fmt.Errorf("cannot read /proc/self/status: %w", err)
	}
	if !utf8.Valid(status) {
		return false, errors.New("cannot read /proc/self/status: stream did not contain valid UTF-8")
	}
	return parseNSpidNested(string(status))
}

func parseNSpidNested(status string) (bool, error) {
	for line := range strings.Lines(status) {
		field, found := strings.CutPrefix(line, "NSpid:")
		if !found {
			continue
		}
		values := strings.Fields(field)
		for _, value := range values {
			if _, err := strconv.ParseInt(value, 10, 64); err != nil {
				return false, fmt.Errorf("malformed /proc/self/status NSpid line: %s",
					strings.TrimSuffix(strings.TrimSuffix(line, "\n"), "\r"))
			}
		}
		return len(values) > 1, nil
	}
	return false, nil
}
