package host

import (
	"errors"
	"fmt"
	"os"
	"strconv"
	"time"

	"golang.org/x/sys/unix"
)

func processGroupPIDs(group int) ([]int, error) {
	nested, err := NestedPIDNamespace()
	if err != nil {
		return nil, err
	}
	if nested {
		return nil, errors.New("cannot verify process group from an ancestor PID namespace's procfs")
	}
	entries, err := os.ReadDir("/proc")
	if err != nil {
		return nil, err
	}
	var pids []int
	for _, entry := range entries {
		pid, err := strconv.ParseUint(entry.Name(), 10, 31)
		if err != nil || pid == 0 {
			continue
		}
		pgid, err := unix.Getpgid(int(pid))
		if errors.Is(err, unix.ESRCH) {
			continue
		}
		if err != nil {
			return nil, fmt.Errorf("read process group for process %d: %w", pid, err)
		}
		if pgid == group {
			pids = append(pids, int(pid))
		}
	}
	return pids, nil
}

func signalDescendant(identity ProcessIdentity, group int, signal unix.Signal, deadline time.Time) error {
	fd, err := unix.PidfdOpen(identity.PID, 0)
	switch {
	case errors.Is(err, unix.ENOSYS):
		return signalDescendantPID(identity, group, signal, deadline)
	case errors.Is(err, unix.ESRCH):
		return nil
	case err != nil:
		return fmt.Errorf("pin process %d for signalling: %w", identity.PID, err)
	}
	defer unix.Close(fd)
	verified, err := verifyDescendantSignal(identity, group)
	if err != nil || !verified || !time.Now().Before(deadline) {
		return err
	}
	err = unix.PidfdSendSignal(fd, signal, nil, 0)
	if errors.Is(err, unix.ENOSYS) {
		return signalDescendantPID(identity, group, signal, deadline)
	}
	return descendantSignalResult(identity.PID, signal, err)
}
