//go:build darwin || linux

package host

import (
	"fmt"
	"os"
)

// ProcessExecutable reports the executable of a live process and whether its file
// identity matches the calling executable.
func ProcessExecutable(pid int) (path string, sameExecutable bool, err error) {
	if err := validatePID(pid); err != nil {
		return "", false, err
	}
	before, err := readProcess(pid)
	if err != nil {
		return "", false, fmt.Errorf("identify process %d: %w", pid, err)
	}
	if before == nil || before.Zombie {
		return "", false, fmt.Errorf("process %d has no live executable", pid)
	}
	path, file, err := readExecutable(pid)
	if err != nil {
		return "", false, fmt.Errorf("read executable for process %d: %w", pid, err)
	}
	_, ownFile, err := readExecutable(os.Getpid())
	if err != nil {
		return "", false, fmt.Errorf("read calling executable: %w", err)
	}
	confirmedPath, confirmedFile, err := readExecutable(pid)
	if err != nil {
		return "", false, fmt.Errorf("confirm executable for process %d: %w", pid, err)
	}
	after, err := readProcess(pid)
	if err != nil {
		return "", false, fmt.Errorf("confirm process %d: %w", pid, err)
	}
	if after == nil || after.Zombie || after.Identity != before.Identity ||
		confirmedPath != path || !os.SameFile(file, confirmedFile) {
		return "", false, fmt.Errorf("process %d changed during executable inspection", pid)
	}
	return path, os.SameFile(file, ownFile), nil
}
