package doctor

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"

	"golang.org/x/sys/unix"
)

const (
	backendVersionTimeout = 2 * time.Second
	backendVersionBytes   = 4096
)

var backendSemVer = regexp.MustCompile(`^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$`)

type backendVersion struct {
	text       string
	release    [3]uint64
	prerelease bool
}

func parseBackendVersion(text string) (backendVersion, bool) {
	parts := backendSemVer.FindStringSubmatch(text)
	if parts == nil {
		return backendVersion{}, false
	}
	version := backendVersion{text: text, prerelease: parts[4] != ""}
	for i := range version.release {
		value, err := strconv.ParseUint(parts[i+1], 10, 64)
		if err != nil {
			return backendVersion{}, false
		}
		version.release[i] = value
	}
	for _, part := range strings.Split(parts[4], ".") {
		if len(part) > 1 && part[0] == '0' && strings.Trim(part, "0123456789") == "" {
			return backendVersion{}, false
		}
	}
	return version, true
}

func backendMinimumVersion(agent string) backendVersion {
	var text string
	switch agent {
	case "claude":
		text = "2.1.337"
	case "codex":
		text = "0.177.3"
	case "opencode":
		text = "2.4.5"
	default:
		panic("missing Director PTY minimum for " + agent)
	}
	version, ok := parseBackendVersion(text)
	if !ok || version.prerelease {
		panic("Director PTY minimum must be a release version: " + text)
	}
	return version
}

func backendVersionCheck(agent, path string) Check {
	name := agent + ".version"
	if path == "" {
		return Check{Name: name, Status: "info", Detail: "unavailable: executable is absent"}
	}
	minimum := backendMinimumVersion(agent)
	version, err := probeBackendVersion(path)
	if err != nil {
		detail := fmt.Sprintf("%s --version %s (minimum Director version: %s)", agent, err, minimum.text)
		return Check{Name: name, Status: "warn", Detail: detail}
	}
	precedence := slices.Compare(version.release[:], minimum.release[:])
	if precedence > 0 || (precedence == 0 && !version.prerelease) {
		return Check{Name: name, Status: "ok", Detail: version.text + " supports Director PTY delivery"}
	}
	return Check{Name: name, Status: "warn", Detail: version.text + " is below the Director PTY minimum of " + minimum.text}
}

func probeBackendVersion(path string) (backendVersion, error) {
	stdout, err := runBackendVersion(path, time.Now().Add(backendVersionTimeout))
	if err != nil {
		return backendVersion{}, err
	}
	if !utf8.ValidString(stdout) {
		return backendVersion{}, errors.New("printed non-UTF-8 output")
	}
	if stdout == "" {
		return backendVersion{}, errors.New("printed no output")
	}
	var version backendVersion
	for _, token := range strings.Fields(backendFirstLine(stdout)) {
		candidate, ok := parseBackendVersion(strings.TrimPrefix(token, "v"))
		if !ok {
			continue
		}
		if version.text != "" {
			return backendVersion{}, errors.New("printed several version tokens")
		}
		version = candidate
	}
	if version.text == "" {
		return backendVersion{}, errors.New("printed no version token")
	}
	return version, nil
}

func backendFirstLine(output string) string {
	line, _, terminated := strings.Cut(output, "\n")
	if terminated {
		return strings.TrimSuffix(line, "\r")
	}
	return line
}

type backendProbeOutput struct {
	text string
	err  error
}

type backendProbeBuffer []byte

func (buffer *backendProbeBuffer) Write(data []byte) (int, error) {
	kept := min(len(data), backendVersionBytes-len(*buffer))
	*buffer = append(*buffer, data[:kept]...)
	return len(data), nil
}

func readBackendProbe(reader *os.File) <-chan backendProbeOutput {
	result := make(chan backendProbeOutput, 1)
	go func() {
		var buffer backendProbeBuffer
		_, err := io.Copy(&buffer, reader)
		result <- backendProbeOutput{text: string(buffer), err: err}
	}()
	return result
}

func runBackendVersion(path string, deadline time.Time) (string, error) {
	stdout, stdoutWrite, err := os.Pipe()
	if err != nil {
		return "", fmt.Errorf("could not start: %s", backendIOError(err))
	}
	defer stdout.Close()
	defer stdoutWrite.Close()
	stderr, stderrWrite, err := os.Pipe()
	if err != nil {
		return "", fmt.Errorf("could not start: %s", backendIOError(err))
	}
	defer stderr.Close()
	defer stderrWrite.Close()
	for _, pipe := range []*os.File{stdout, stderr} {
		if err := pipe.SetReadDeadline(deadline); err != nil {
			return "", fmt.Errorf("output could not be read: %s", backendIOError(err))
		}
	}

	// Owned pipes keep child exit observable while a descendant still holds the output open.
	cmd := exec.Command(path, "--version")
	cmd.Stdout, cmd.Stderr = stdoutWrite, stderrWrite
	if err := cmd.Start(); err != nil {
		return "", fmt.Errorf("could not start: %s", backendIOError(err))
	}
	stdoutWrite.Close()
	stderrWrite.Close()
	out, diagnostics := readBackendProbe(stdout), readBackendProbe(stderr)
	wait := make(chan error, 1)
	go func() { wait <- cmd.Wait() }()
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	var waitErr error
	select {
	case waitErr = <-wait:
	case <-timer.C:
		select {
		case waitErr = <-wait:
		default:
			killErr := cmd.Process.Kill()
			if killErr != nil && !errors.Is(killErr, os.ErrProcessDone) {
				return "", fmt.Errorf("could not stop after its deadline: %s", backendIOError(killErr))
			}
			waitErr = <-wait
			if killErr == nil {
				return "", errors.New("did not finish within its deadline")
			}
		}
	}
	output, diagnostic := <-out, <-diagnostics
	for _, err := range []error{output.err, diagnostic.err} {
		if errors.Is(err, os.ErrDeadlineExceeded) {
			return "", errors.New("output did not close within its deadline")
		}
		if err != nil {
			return "", fmt.Errorf("output could not be read: %s", backendIOError(err))
		}
	}
	if waitErr != nil {
		return "", backendProbeExit(waitErr, diagnostic.text)
	}
	return output.text, nil
}

func backendProbeExit(err error, diagnostic string) error {
	var exit *exec.ExitError
	if !errors.As(err, &exit) {
		return fmt.Errorf("output could not be read: %s", backendIOError(err))
	}
	status := exit.Sys().(syscall.WaitStatus)
	detail := fmt.Sprintf("exited with exit status: %d", status.ExitStatus())
	if status.Signaled() {
		signal := status.Signal()
		detail = fmt.Sprintf("exited with signal: %d", signal)
		if name := unix.SignalName(signal); name != "" {
			detail += " (" + name + ")"
		}
		if status.CoreDump() {
			detail += " (core dumped)"
		}
	}
	line := backendFirstLine(strings.ToValidUTF8(diagnostic, "\uFFFD"))
	if strings.TrimSpace(line) != "" {
		detail += ": " + line
	}
	return errors.New(detail)
}
