//go:build darwin || linux

package host

import (
	"errors"
	"fmt"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
)

type DescendantRecovery struct {
	Complete    bool
	Diagnostics []string
}

const (
	descendantUnanchored = "descendant ownership cannot be anchored to the recorded child generation"
	descendantAnchorLost = "descendant ownership lost its recorded process generation"
	descendantsRemain    = "verified descendants remain after the original cleanup deadline"
)

func LiveProcessGroupMembers(group int) ([]ProcessIdentity, error) {
	if err := validatePID(group); err != nil {
		return nil, err
	}
	pids, err := processGroupPIDs(group)
	if err != nil {
		return nil, err
	}
	return liveProcessGroupMembers(group, pids)
}

func SignalVerifiedProcess(identity ProcessIdentity, group int, signal syscall.Signal, deadline time.Time) error {
	if err := validatePID(identity.PID); err != nil {
		return err
	}
	if err := validatePID(group); err != nil {
		return err
	}
	return signalDescendant(identity, group, signal, deadline)
}

func liveProcessGroupMembers(group int, pids []int) ([]ProcessIdentity, error) {
	var live []ProcessIdentity
	for _, pid := range pids {
		info, err := inspectDescendant(pid)
		if err != nil {
			return nil, err
		}
		if info != nil && !info.Zombie && info.ProcessGroupID == group {
			live = append(live, info.Identity)
		}
	}
	return live, nil
}

func inspectDescendant(pid int) (*ProcessInfo, error) {
	info, err := InspectProcess(pid)
	if err != nil {
		// A process can exit between the identity observation and the executable read.
		if current, probeErr := readProcess(pid); probeErr == nil && (current == nil || current.Zombie) {
			return current, nil
		}
	}
	return info, err
}

func RecoverDescendants(child *ProcessIdentity, termDeadline, cleanupDeadline time.Time) (DescendantRecovery, error) {
	complete := DescendantRecovery{Complete: true}
	if child == nil {
		return complete, nil
	}
	group := child.PID
	if err := validatePID(group); err != nil {
		return DescendantRecovery{}, err
	}
	leader, err := inspectDescendant(group)
	if err != nil {
		return DescendantRecovery{}, err
	}
	if leader == nil || leader.Zombie || leader.Identity != *child {
		members, err := LiveProcessGroupMembers(group)
		if err != nil {
			return DescendantRecovery{}, err
		}
		if len(members) != 0 {
			return incompleteDescendants(descendantUnanchored), nil
		}
		return complete, nil
	}
	if leader.ProcessGroupID != group || group == unix.Getpgrp() {
		return DescendantRecovery{}, fmt.Errorf("recorded child %d does not own a dedicated process group", group)
	}

	owned := map[int]ProcessIdentity{child.PID: *child}
	for _, phase := range []struct {
		signal unix.Signal
		until  time.Time
	}{
		{unix.SIGTERM, earlierDeadline(termDeadline, cleanupDeadline)},
		{unix.SIGKILL, cleanupDeadline},
	} {
		members, anchored, err := observeDescendantGroup(group, owned)
		if err != nil {
			return DescendantRecovery{}, err
		}
		if len(members) > 0 && !anchored {
			return incompleteDescendants(descendantAnchorLost), nil
		}
		for _, member := range members {
			owned[member.PID] = member
		}
		for _, member := range members {
			if !time.Now().Before(cleanupDeadline) {
				break
			}
			if err := signalDescendant(member, group, phase.signal, cleanupDeadline); err != nil {
				return DescendantRecovery{}, err
			}
		}
		gone, err := waitForDescendants(group, owned, phase.until)
		if err != nil {
			return DescendantRecovery{}, err
		}
		if gone {
			return complete, nil
		}
	}
	members, anchored, err := observeDescendantGroup(group, owned)
	if err != nil {
		return DescendantRecovery{}, err
	}
	if len(members) != 0 {
		if !anchored {
			return incompleteDescendants(descendantAnchorLost), nil
		}
		return incompleteDescendants(descendantsRemain), nil
	}
	alive, err := anyLiveDescendant(owned)
	if err != nil {
		return DescendantRecovery{}, err
	}
	if alive {
		return incompleteDescendants(descendantsRemain), nil
	}
	return complete, nil
}

func observeDescendantGroup(group int, owned map[int]ProcessIdentity) ([]ProcessIdentity, bool, error) {
	pids, err := processGroupPIDs(group)
	if err != nil {
		return nil, false, err
	}
	members, err := liveProcessGroupMembers(group, pids)
	if err != nil {
		return nil, false, err
	}
	anchored := false
	for _, pid := range pids {
		identity, known := owned[pid]
		if !known {
			continue
		}
		current, err := inspectDescendant(pid)
		if err != nil {
			return nil, false, err
		}
		if current != nil && current.Identity == identity && (current.Zombie || current.ProcessGroupID == group) {
			anchored = true
		}
	}
	for _, member := range members {
		if recorded, known := owned[member.PID]; known && recorded != member && anchored {
			return nil, false, fmt.Errorf("recovery descendant PID generation changed: %d", member.PID)
		}
	}
	return members, anchored, nil
}

func waitForDescendants(group int, owned map[int]ProcessIdentity, deadline time.Time) (bool, error) {
	const interval = 10 * time.Millisecond
	for time.Now().Before(deadline) {
		alive, err := anyLiveDescendant(owned)
		if err != nil {
			return false, err
		}
		if !alive {
			members, err := LiveProcessGroupMembers(group)
			if err != nil {
				return false, err
			}
			if len(members) == 0 {
				return true, nil
			}
		}
		time.Sleep(min(interval, time.Until(deadline)))
	}
	return false, nil
}

func anyLiveDescendant(owned map[int]ProcessIdentity) (bool, error) {
	for _, identity := range owned {
		info, err := readProcess(identity.PID)
		if err != nil {
			return false, err
		}
		if info != nil && !info.Zombie && info.Identity == identity {
			return true, nil
		}
	}
	return false, nil
}

func verifyDescendantSignal(identity ProcessIdentity, group int) (bool, error) {
	info, err := inspectDescendant(identity.PID)
	if err != nil || info == nil || info.Zombie || info.ProcessGroupID != group {
		return false, err
	}
	if info.Identity != identity {
		return false, fmt.Errorf("recovery descendant PID generation changed: %d", identity.PID)
	}
	return true, nil
}

func signalDescendantPID(identity ProcessIdentity, group int, signal unix.Signal, deadline time.Time) error {
	verified, err := verifyDescendantSignal(identity, group)
	if err != nil || !verified || !time.Now().Before(deadline) {
		return err
	}
	return descendantSignalResult(identity.PID, signal, unix.Kill(identity.PID, signal))
}

func descendantSignalResult(pid int, signal unix.Signal, err error) error {
	if err == nil || errors.Is(err, unix.ESRCH) {
		return nil
	}
	return fmt.Errorf("signal process %d with %s: %w", pid, signal, err)
}

func incompleteDescendants(diagnostic string) DescendantRecovery {
	return DescendantRecovery{Diagnostics: []string{diagnostic}}
}

func earlierDeadline(a, b time.Time) time.Time {
	if a.Before(b) {
		return a
	}
	return b
}
