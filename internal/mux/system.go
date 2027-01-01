package mux

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"
)

type SystemRunner struct{}

func (SystemRunner) BinaryExists(name string) bool {
	for dir := range strings.SplitSeq(os.Getenv("PATH"), string(os.PathListSeparator)) {
		if !filepath.IsAbs(dir) {
			continue
		}
		path := name
		if !filepath.IsAbs(name) {
			path = dir + "/" + name
		}
		if info, err := os.Stat(path); err == nil && info.Mode().IsRegular() && info.Mode().Perm()&0o111 != 0 {
			return true
		}
	}
	return false
}

func (SystemRunner) Run(argv []string) (string, error) {
	return runSystemCommand(context.Background(), argv)
}

func (SystemRunner) RunFor(argv []string, timeout time.Duration) (string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	return runSystemCommand(ctx, argv)
}

func runSystemCommand(ctx context.Context, argv []string) (string, error) {
	if systemCommandExpired(ctx) {
		return "", systemDeadlineBeforeLaunch()
	}
	if len(argv) == 0 {
		return "", &RunFailure{Kind: RunNotStarted, Detail: "argv must carry the program"}
	}
	cmd := exec.CommandContext(ctx, argv[0], argv[1:]...)
	// Rust's subprocess lookup accepts relative PATH entries, even though its
	// separate binary availability probe requires absolute PATH entries.
	if errors.Is(cmd.Err, exec.ErrDot) {
		cmd.Err = nil
	}
	// The collector owns timeout cleanup and waits for the child to be reaped.
	cmd.Cancel = nil

	stdout, childStdout, err := os.Pipe()
	if err != nil {
		return "", systemSpawnFailure(err)
	}
	defer stdout.Close()
	defer childStdout.Close()
	stderr, childStderr, err := os.Pipe()
	if err != nil {
		return "", systemSpawnFailure(err)
	}
	defer stderr.Close()
	defer childStderr.Close()
	cmd.Stdout, cmd.Stderr = childStdout, childStderr
	if systemCommandExpired(ctx) {
		return "", systemDeadlineBeforeLaunch()
	}
	if err := cmd.Start(); err != nil {
		return "", systemSpawnFailure(err)
	}
	childStdout.Close()
	childStderr.Close()
	return collectSystemCommand(ctx, cmd, stdout, stderr)
}

type systemStream struct {
	data []byte
	err  error
}

func readSystemStream(pipe *os.File) <-chan systemStream {
	ready := make(chan systemStream, 1)
	go func() {
		data, err := io.ReadAll(pipe)
		ready <- systemStream{data: data, err: err}
	}()
	return ready
}

func collectSystemCommand(ctx context.Context, cmd *exec.Cmd, stdout, stderr *os.File) (_ string, failure error) {
	out, diagnostic := readSystemStream(stdout), readSystemStream(stderr)
	exited := make(chan error, 1)
	go func() { exited <- cmd.Wait() }()
	done := exited
	defer func() {
		// A descendant can keep a write end open after cmd.Wait reaps the direct child.
		stdout.Close()
		stderr.Close()
		if done != nil {
			if err := cmd.Process.Kill(); err != nil && !errors.Is(err, os.ErrProcessDone) {
				failure = systemCleanupFailure(failure, cmd.Process.Pid, "kill", err)
			}
			if err := <-done; err != nil && !isSystemExitError(err) {
				failure = systemCleanupFailure(failure, cmd.Process.Pid, "wait", err)
			}
		}
		if out != nil {
			<-out
		}
		if diagnostic != nil {
			<-diagnostic
		}
	}()

	var output, stderrOutput []byte
	var waitErr error
	for done != nil || out != nil || diagnostic != nil {
		select {
		case err := <-done:
			waitErr = err
			done = nil
			if err != nil && !isSystemExitError(err) {
				return "", &RunFailure{Kind: RunFailed, Detail: systemIOMessage(err)}
			}
		case stream := <-out:
			out = nil
			if stream.err != nil {
				return "", &RunFailure{Kind: RunFailed, Detail: systemIOMessage(stream.err)}
			}
			output = stream.data
		case stream := <-diagnostic:
			diagnostic = nil
			if stream.err != nil {
				return "", &RunFailure{Kind: RunFailed, Detail: systemIOMessage(stream.err)}
			}
			stderrOutput = stream.data
		case <-ctx.Done():
			return "", &RunFailure{Kind: RunTimeout}
		}
	}
	if systemCommandExpired(ctx) {
		return "", &RunFailure{Kind: RunTimeout}
	}
	if waitErr != nil {
		return "", &RunFailure{Kind: RunFailed, Detail: systemLossyUTF8(stderrOutput)}
	}
	return systemLossyUTF8(output), nil
}

func systemCommandExpired(ctx context.Context) bool {
	deadline, bounded := ctx.Deadline()
	return bounded && !time.Now().Before(deadline)
}

func systemDeadlineBeforeLaunch() *RunFailure {
	return &RunFailure{Kind: RunNotStarted, Detail: "command deadline expired before launch"}
}

func systemSpawnFailure(err error) *RunFailure {
	switch {
	case errors.Is(err, context.DeadlineExceeded):
		return systemDeadlineBeforeLaunch()
	case errors.Is(err, syscall.ENOENT), errors.Is(err, exec.ErrNotFound):
		return &RunFailure{Kind: RunBinaryNotFound, Detail: systemIOMessage(syscall.ENOENT)}
	default:
		return &RunFailure{Kind: RunNotStarted, Detail: systemIOMessage(err)}
	}
}

func isSystemExitError(err error) bool {
	var exit *exec.ExitError
	return errors.As(err, &exit)
}

func systemCleanupFailure(primary error, pid int, operation string, err error) error {
	diagnostic := fmt.Sprintf("cleanup failed for child %d %s: %s", pid, operation, systemIOMessage(err))
	var failure *RunFailure
	if errors.As(primary, &failure) && failure.Kind == RunFailed {
		return &RunFailure{Kind: RunFailed, Detail: failure.Detail + "\n" + diagnostic}
	}
	fmt.Fprintln(os.Stderr, diagnostic)
	return primary
}

func systemIOMessage(err error) string {
	var errno syscall.Errno
	if errors.As(err, &errno) {
		message := errno.Error()
		return fmt.Sprintf("%s%s (os error %d)", strings.ToUpper(message[:1]), message[1:], errno)
	}
	return err.Error()
}

func systemLossyUTF8(data []byte) string {
	if utf8.Valid(data) {
		return string(data)
	}
	var text strings.Builder
	for len(data) > 0 {
		r, size := utf8.DecodeRune(data)
		if r == utf8.RuneError && size == 1 {
			// Rust replaces the valid prefix of a malformed sequence as a unit.
			for size < len(data) && !utf8.FullRune(data[:size]) {
				size++
			}
			if utf8.FullRune(data[:size]) {
				size = max(1, size-1)
			}
		}
		text.WriteRune(r)
		data = data[size:]
	}
	return text.String()
}
