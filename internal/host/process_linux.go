package host

import (
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"

	"golang.org/x/sys/unix"
)

func processDirectory(pid int) string {
	return "/proc/" + strconv.Itoa(pid)
}

func readProcess(pid int) (*ProcessInfo, error) {
	stat, err := os.ReadFile(processDirectory(pid) + "/stat")
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ESRCH) {
		// Procfs can hide an existing process, so require independent evidence of absence.
		if probeErr := unix.Kill(pid, 0); errors.Is(probeErr, unix.ESRCH) {
			return nil, nil
		}
	}
	if err != nil {
		return nil, err
	}
	record := string(stat)
	prefix := strconv.Itoa(pid) + " ("
	end := strings.LastIndexByte(record, ')')
	if !strings.HasPrefix(record, prefix) || end < len(prefix) || !strings.HasPrefix(record[end+1:], " ") {
		return nil, fmt.Errorf("malformed stat for process %d", pid)
	}
	fields := strings.Fields(record[end+1:])
	if len(fields) < 20 || len(fields[0]) != 1 {
		return nil, fmt.Errorf("malformed stat for process %d", pid)
	}
	parent, err := strconv.ParseUint(fields[1], 10, 31)
	if err != nil {
		return nil, fmt.Errorf("read parent PID for process %d: %w", pid, err)
	}
	group, err := strconv.ParseUint(fields[2], 10, 31)
	if err != nil {
		return nil, fmt.Errorf("read process group for process %d: %w", pid, err)
	}
	start, err := strconv.ParseUint(fields[19], 10, 64)
	if err != nil {
		return nil, fmt.Errorf("read start ticks for process %d: %w", pid, err)
	}
	boot, err := os.ReadFile("/proc/sys/kernel/random/boot_id")
	if err != nil {
		return nil, err
	}
	bootID := strings.TrimSpace(string(boot))
	if bootID == "" {
		return nil, fmt.Errorf("missing Linux boot ID")
	}
	return &ProcessInfo{
		Identity:       ProcessIdentity{PID: pid, StartIdentity: bootID + ":" + strconv.FormatUint(start, 10)},
		ParentPID:      int(parent),
		ProcessGroupID: int(group),
		Zombie:         fields[0] == "Z",
	}, nil
}

func readLiveProcess(info *ProcessInfo) error {
	directory := processDirectory(info.Identity.PID)
	status, err := os.ReadFile(directory + "/status")
	if err != nil {
		return err
	}
	info.RealUID, info.EffectiveUID, err = statusCredentials(string(status), "Uid")
	if err != nil {
		return err
	}
	info.RealGID, info.EffectiveGID, err = statusCredentials(string(status), "Gid")
	if err != nil {
		return err
	}
	info.Executable, err = os.Readlink(directory + "/exe")
	return err
}

func statusCredentials(status, field string) (int, int, error) {
	for line := range strings.SplitSeq(status, "\n") {
		name, values, _ := strings.Cut(line, ":")
		if name != field {
			continue
		}
		ids := strings.Fields(values)
		if len(ids) != 4 {
			break
		}
		real, err := strconv.ParseUint(ids[0], 10, 32)
		if err != nil {
			return 0, 0, fmt.Errorf("read real %s: %w", field, err)
		}
		effective, err := strconv.ParseUint(ids[1], 10, 32)
		if err != nil {
			return 0, 0, fmt.Errorf("read effective %s: %w", field, err)
		}
		return int(real), int(effective), nil
	}
	return 0, 0, fmt.Errorf("missing or malformed %s in process status", field)
}
