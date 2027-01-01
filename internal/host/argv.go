//go:build darwin || linux

package host

import "fmt"

// ProcessArgv reads the native argument vector of a single process generation.
func ProcessArgv(pid int) ([]string, error) {
	if err := validatePID(pid); err != nil {
		return nil, err
	}
	before, err := readProcess(pid)
	if err != nil || before == nil {
		return nil, err
	}
	argv, readErr := readProcessArgv(before)
	after, err := readProcess(pid)
	if err != nil || after == nil {
		return nil, err
	}
	if before.Identity != after.Identity || before.ParentPID != after.ParentPID || before.Zombie != after.Zombie {
		return nil, fmt.Errorf("process %d ancestry changed during argument verification", pid)
	}
	if readErr != nil {
		return nil, fmt.Errorf("cannot read arguments for process %d: %w", pid, readErr)
	}
	return argv, nil
}
