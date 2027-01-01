package backend

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/install"
	"golang.org/x/sys/unix"
)

const backendVersionBytes = 4096

func ResolveExecutable(agent string) string {
	if _, ok := Lookup(agent); !ok {
		return ""
	}
	for _, dir := range filepath.SplitList(os.Getenv("PATH")) {
		if !filepath.IsAbs(dir) {
			continue
		}
		// Preserve traversal through symlinks in the PATH entry.
		candidate := strings.TrimSuffix(dir, "/") + "/" + agent
		if info, err := os.Stat(candidate); err == nil && IsExecutableFile(info) {
			return candidate
		}
	}
	return ""
}

func IsExecutableFile(info fs.FileInfo) bool {
	return info.Mode().IsRegular() && info.Mode().Perm()&0o111 != 0
}

func EnsureAvailable(agent, mode string) (string, error) {
	home, err := config.Home()
	if err != nil {
		return "", err
	}
	paths, err := install.AgentPaths(home, agent)
	if err != nil {
		return "", err
	}
	executable := ResolveExecutable(agent)
	if executable == "" {
		return "", fmt.Errorf("binary %s not found on PATH", agent)
	}
	if agent != string(OpenCode) {
		return executable, nil
	}
	for _, preset := range paths.Presets {
		if filepath.Base(preset.Source) == mode+".md" {
			if _, err := os.ReadFile(preset.Target); err != nil {
				return "", fmt.Errorf("cannot read opencode agent preset at %s: %s; run 'cafleet setup --coding-agent opencode' first", preset.Target, IOErrorDetail(err))
			}
			return executable, nil
		}
	}
	return "", fmt.Errorf("unknown opencode preset mode %q", mode)
}

var backendSemVer = regexp.MustCompile(`^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$`)

type backendVersion struct {
	release    [3]uint64
	prerelease bool
}

func parseBackendVersion(text string) (backendVersion, bool) {
	parts := backendSemVer.FindStringSubmatch(text)
	if parts == nil {
		return backendVersion{}, false
	}
	version := backendVersion{prerelease: parts[4] != ""}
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

func MeetsReleaseMinimum(versionText, minimumText string) bool {
	version, validVersion := parseBackendVersion(versionText)
	minimum, validMinimum := parseBackendVersion(minimumText)
	if !validVersion || !validMinimum || minimum.prerelease {
		panic("version comparison requires a valid native version and a release minimum")
	}
	precedence := slices.Compare(version.release[:], minimum.release[:])
	return precedence > 0 || (precedence == 0 && !version.prerelease)
}

func ProbeNativeVersion(agent, executable string, deadline time.Time) (string, error) {
	stdout, err := runBackendVersion(executable, deadline)
	if err == nil {
		var version string
		version, err = versionToken(stdout)
		if err == nil {
			return version, nil
		}
	}
	return "", fmt.Errorf("%s --version %w", agent, err)
}

func versionToken(stdout string) (string, error) {
	if !utf8.ValidString(stdout) {
		return "", errors.New("printed non-UTF-8 output")
	}
	if stdout == "" {
		return "", errors.New("printed no output")
	}
	var version string
	for _, token := range strings.Fields(backendFirstLine(stdout)) {
		token = strings.TrimPrefix(token, "v")
		_, ok := parseBackendVersion(token)
		if !ok {
			continue
		}
		if version != "" {
			return "", errors.New("printed several version tokens")
		}
		version = token
	}
	if version == "" {
		return "", errors.New("printed no version token")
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
	if deadline.IsZero() {
		deadline = time.Now()
	}
	stdout, stdoutWrite, err := os.Pipe()
	if err != nil {
		return "", fmt.Errorf("could not start: %s", IOErrorDetail(err))
	}
	defer stdout.Close()
	defer stdoutWrite.Close()
	stderr, stderrWrite, err := os.Pipe()
	if err != nil {
		return "", fmt.Errorf("could not start: %s", IOErrorDetail(err))
	}
	defer stderr.Close()
	defer stderrWrite.Close()
	for _, pipe := range []*os.File{stdout, stderr} {
		if err := pipe.SetReadDeadline(deadline); err != nil {
			return "", fmt.Errorf("output could not be read: %s", IOErrorDetail(err))
		}
	}

	// Owned pipes keep child exit observable while a descendant still holds the output open.
	cmd := exec.Cmd{Path: path, Args: []string{path, "--version"}, Stdout: stdoutWrite, Stderr: stderrWrite}
	if err := cmd.Start(); err != nil {
		return "", fmt.Errorf("could not start: %s", IOErrorDetail(err))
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
			waitErr = <-wait
			if killErr != nil && !errors.Is(killErr, os.ErrProcessDone) {
				return "", fmt.Errorf("could not stop after its deadline: %s", IOErrorDetail(killErr))
			}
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
			return "", fmt.Errorf("output could not be read: %s", IOErrorDetail(err))
		}
	}
	if !time.Now().Before(deadline) {
		return "", errors.New("output did not close within its deadline")
	}
	if waitErr != nil {
		return "", backendProbeExit(waitErr, diagnostic.text)
	}
	return output.text, nil
}

func backendProbeExit(err error, diagnostic string) error {
	var exit *exec.ExitError
	if !errors.As(err, &exit) {
		return fmt.Errorf("output could not be read: %s", IOErrorDetail(err))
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
	line := backendLossyUTF8([]byte(backendFirstLine(diagnostic)))
	if strings.TrimSpace(line) != "" {
		detail += ": " + line
	}
	return errors.New(detail)
}

func IOErrorDetail(err error) string {
	var errno syscall.Errno
	if !errors.As(err, &errno) {
		return err.Error()
	}
	text := errno.Error()
	first, size := utf8.DecodeRuneInString(text)
	return fmt.Sprintf("%c%s (os error %d)", unicode.ToUpper(first), text[size:], errno)
}
