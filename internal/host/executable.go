//go:build darwin || linux

package host

import (
	"fmt"
	"os"
)

// ProcessExecutable reports the executable of a live process and whether its file
// identity matches the calling executable.
func ProcessExecutable(pid int) (path string, sameExecutable bool, err error) {
	_, path, file, err := processExecutableSnapshot(pid)
	if err != nil {
		return "", false, err
	}
	_, ownFile, err := readExecutable(os.Getpid())
	if err != nil {
		return "", false, fmt.Errorf("read calling executable: %w", err)
	}
	return path, os.SameFile(file, ownFile), nil
}

func ProcessExecutableMatches(identity ProcessIdentity, expected os.FileInfo) (bool, error) {
	live, _, file, err := processExecutableSnapshot(identity.PID)
	if err != nil {
		return false, err
	}
	return live == identity && os.SameFile(file, expected), nil
}

func processExecutableSnapshot(pid int) (ProcessIdentity, string, os.FileInfo, error) {
	if err := validatePID(pid); err != nil {
		return ProcessIdentity{}, "", nil, err
	}
	before, err := readProcess(pid)
	if err != nil {
		return ProcessIdentity{}, "", nil, fmt.Errorf("identify process %d: %w", pid, err)
	}
	if before == nil || before.Zombie {
		return ProcessIdentity{}, "", nil, fmt.Errorf("process %d has no live executable", pid)
	}
	path, file, err := readExecutable(pid)
	if err != nil {
		return ProcessIdentity{}, "", nil, fmt.Errorf("read executable for process %d: %w", pid, err)
	}
	confirmedPath, confirmedFile, err := readExecutable(pid)
	if err != nil {
		return ProcessIdentity{}, "", nil, fmt.Errorf("confirm executable for process %d: %w", pid, err)
	}
	after, err := readProcess(pid)
	if err != nil {
		return ProcessIdentity{}, "", nil, fmt.Errorf("confirm process %d: %w", pid, err)
	}
	if after == nil || after.Zombie || after.Identity != before.Identity ||
		confirmedPath != path || !os.SameFile(file, confirmedFile) {
		return ProcessIdentity{}, "", nil, fmt.Errorf("process %d changed during executable inspection", pid)
	}
	return after.Identity, path, file, nil
}
