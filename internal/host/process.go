//go:build darwin || linux

package host

import (
	"fmt"
	"math"
)

type ProcessIdentity struct {
	PID           int
	StartIdentity string
}

type ProcessInfo struct {
	Identity                  ProcessIdentity
	ParentPID, ProcessGroupID int
	RealUID, EffectiveUID     int
	RealGID, EffectiveGID     int
	Executable                string
	Zombie                    bool
}

func (identity ProcessIdentity) Matches() (bool, error) {
	if err := validatePID(identity.PID); err != nil {
		return false, err
	}
	current, err := readProcess(identity.PID)
	if err != nil {
		return false, err
	}
	return current != nil && current.Identity == identity, nil
}

func InspectProcess(pid int) (*ProcessInfo, error) {
	info, err := InspectProcessState(pid)
	if err != nil || info == nil || info.Zombie {
		return info, err
	}
	observed := *info
	if err := readLiveProcess(info); err != nil {
		return nil, fmt.Errorf("inspect live process %d: %w", pid, err)
	}
	confirmed := observed
	if err := readLiveProcess(&confirmed); err != nil {
		return nil, fmt.Errorf("confirm live process %d: %w", pid, err)
	}
	current, err := readProcess(pid)
	if err != nil {
		return nil, err
	}
	if current == nil || *current != observed || confirmed != *info {
		return nil, fmt.Errorf("process %d changed during inspection", pid)
	}
	return info, nil
}

// InspectProcessState reports identity, parent, group and zombie state from a single kernel record.
func InspectProcessState(pid int) (*ProcessInfo, error) {
	if err := validatePID(pid); err != nil {
		return nil, err
	}
	return readProcess(pid)
}

func validatePID(pid int) error {
	if pid <= 0 || pid > math.MaxInt32 {
		return fmt.Errorf("invalid process ID %d", pid)
	}
	return nil
}
