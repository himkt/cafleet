package host

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"syscall"
	"unsafe"

	"golang.org/x/sys/unix"
)

func readProcess(pid int) (*ProcessInfo, error) {
	record, err := unix.SysctlRaw("kern.proc.pid", pid)
	if err != nil {
		return nil, fmt.Errorf("read process %d: %w", pid, err)
	}
	if len(record) == 0 {
		return nil, nil
	}
	if len(record) != unix.SizeofKinfoProc {
		return nil, fmt.Errorf("unexpected kinfo_proc size %d for process %d", len(record), pid)
	}
	// Darwin's LP64 kinfo_proc starts with extern_proc, including its start timeval,
	// state and PID. Read only scalar fields, since the record also holds kernel pointers.
	seconds := int64(binary.NativeEndian.Uint64(record[0:8]))
	micros := int32(binary.NativeEndian.Uint32(record[8:12]))
	state := record[36]
	reportedPID := int32(binary.NativeEndian.Uint32(record[40:44]))
	var layout unix.KinfoProc
	const parentOffset = unsafe.Offsetof(layout.Eproc) + unsafe.Offsetof(layout.Eproc.Ppid)
	const groupOffset = unsafe.Offsetof(layout.Eproc) + unsafe.Offsetof(layout.Eproc.Pgid)
	parent := int32(binary.NativeEndian.Uint32(record[parentOffset : parentOffset+4]))
	group := int32(binary.NativeEndian.Uint32(record[groupOffset : groupOffset+4]))
	if int(reportedPID) != pid || seconds <= 0 || micros < 0 || micros >= 1_000_000 {
		return nil, fmt.Errorf("invalid kinfo_proc identity for process %d", pid)
	}
	const zombieState = 5
	return &ProcessInfo{
		Identity:       ProcessIdentity{PID: pid, StartIdentity: fmt.Sprintf("%d:%d", seconds, micros)},
		ParentPID:      int(parent),
		ProcessGroupID: int(group),
		Zombie:         state == zombieState,
	}, nil
}

func readLiveProcess(info *ProcessInfo) error {
	const (
		procPIDPathInfo     = 11
		procPIDShortBSDInfo = 13
	)
	pid := info.Identity.PID
	var credentials struct {
		pid, parent, group, state uint32
		command                   [16]byte
		flags                     uint32
		euid, egid, ruid, rgid    uint32
		svuid, svgid, reserved    uint32
	}
	size := unsafe.Sizeof(credentials)
	n, err := procPIDInfo(pid, procPIDShortBSDInfo, unsafe.Pointer(&credentials), size)
	if err != nil {
		return fmt.Errorf("read credentials: %w", err)
	}
	if n != size || int(credentials.pid) != pid {
		return fmt.Errorf("invalid proc_bsdshortinfo record for process %d", pid)
	}
	var path [4096]byte
	if _, err := procPIDInfo(pid, procPIDPathInfo, unsafe.Pointer(&path[0]), uintptr(len(path))); err != nil {
		return fmt.Errorf("read executable path: %w", err)
	}
	end := bytes.IndexByte(path[:], 0)
	if end <= 0 {
		return fmt.Errorf("invalid executable path for process %d", pid)
	}
	info.ParentPID = int(credentials.parent)
	info.ProcessGroupID = int(credentials.group)
	info.RealUID = int(credentials.ruid)
	info.EffectiveUID = int(credentials.euid)
	info.RealGID = int(credentials.rgid)
	info.EffectiveGID = int(credentials.egid)
	info.Executable = string(path[:end])
	return nil
}

func procPIDInfo(pid, flavor int, buffer unsafe.Pointer, size uintptr) (uintptr, error) {
	const procInfoCallPIDInfo = 2
	n, _, errno := syscall.Syscall6(unix.SYS_PROC_INFO, procInfoCallPIDInfo, uintptr(pid),
		uintptr(flavor), 0, uintptr(buffer), size)
	if errno != 0 {
		return 0, errno
	}
	return n, nil
}
