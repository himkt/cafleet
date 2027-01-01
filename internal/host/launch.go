//go:build darwin || linux

package host

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"golang.org/x/sys/unix"
)

var errLaunchRegularFile = errors.New("expected a regular file")

func ResolveLaunchExecutable(command, cwd string) (string, error) {
	if strings.ContainsRune(command, '/') {
		path := joinLaunchPath(cwd, command)
		if err := launchExecuteAccess(path); err != nil {
			return "", fmt.Errorf("cannot resolve executable %q: %s", command, launchOSDiagnostic(err))
		}
		return path, nil
	}
	var denied error
	if path, set := os.LookupEnv("PATH"); set {
		for dir := range strings.SplitSeq(path, string(os.PathListSeparator)) {
			candidate := joinLaunchPath(joinLaunchPath(cwd, dir), command)
			err := launchExecuteAccess(candidate)
			switch {
			case err == nil:
				return candidate, nil
			case errors.Is(err, fs.ErrNotExist), errors.Is(err, syscall.ENOTDIR),
				errors.Is(err, syscall.EINVAL), errors.Is(err, fs.ErrInvalid), errors.Is(err, errLaunchRegularFile):
				continue
			case errors.Is(err, fs.ErrPermission):
				if denied == nil {
					denied = err
				}
			default:
				return "", fmt.Errorf("cannot access executable %q: %s", candidate, launchOSDiagnostic(err))
			}
		}
	}
	if denied != nil {
		return "", fmt.Errorf("cannot execute %q from PATH: %s", command, launchOSDiagnostic(denied))
	}
	return "", fmt.Errorf("executable %q not found on PATH", command)
}

func joinLaunchPath(base, path string) string {
	if filepath.IsAbs(path) {
		return path
	}
	if path == "" {
		return base
	}
	// The kernel resolves parent components relative to followed symlink targets.
	if strings.HasSuffix(base, "/") {
		return base + path
	}
	return base + "/" + path
}

func launchExecuteAccess(path string) error {
	info, err := os.Stat(path)
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() {
		return errLaunchRegularFile
	}
	return unix.Access(path, unix.X_OK)
}

func launchOSDiagnostic(err error) string {
	var errno syscall.Errno
	if !errors.As(err, &errno) {
		return err.Error()
	}
	message := errno.Error()
	first, size := utf8.DecodeRuneInString(message)
	return fmt.Sprintf("%c%s (os error %d)", unicode.ToUpper(first), message[size:], errno)
}
