package host

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"syscall"
	"unicode/utf8"
	"unsafe"

	"golang.org/x/sys/unix"
)

func NestedPIDNamespace() (bool, error) {
	return false, nil
}

func readProcessArgv(process *ProcessInfo) ([]string, error) {
	limit, err := unix.SysctlUint32("kern.argmax")
	if err != nil {
		return nil, fmt.Errorf("read kernel argument size limit: %w", err)
	}
	if limit <= 4 {
		return nil, fmt.Errorf("invalid kernel argument size limit %d", limit)
	}
	record, err := readDarwinArgvRecord(process.Identity.PID, limit)
	if err == nil {
		return decodeDarwinArgv(record)
	}
	caller := unix.Geteuid()
	if !errors.Is(err, unix.EINVAL) || caller == 0 || process.Zombie {
		return nil, err
	}
	current, inspectErr := InspectProcess(process.Identity.PID)
	if inspectErr != nil {
		return nil, inspectErr
	}
	const loginPath = "/usr/bin/login"
	if current != nil && !current.Zombie && current.Identity == process.Identity &&
		current.ParentPID == process.ParentPID && current.Executable == loginPath &&
		current.RealUID == caller && current.EffectiveUID == 0 {
		return []string{loginPath}, nil
	}
	return nil, err
}

func readDarwinArgvRecord(pid int, limit uint32) ([]byte, error) {
	const kernProcArgs2 = 49
	mib := [...]int32{unix.CTL_KERN, kernProcArgs2, int32(pid)}
	record := make([]byte, limit)
	size := uintptr(len(record))
	_, _, errno := syscall.Syscall6(unix.SYS_SYSCTL,
		uintptr(unsafe.Pointer(&mib[0])), uintptr(len(mib)),
		uintptr(unsafe.Pointer(&record[0])), uintptr(unsafe.Pointer(&size)), 0, 0)
	if errno != 0 {
		return nil, errno
	}
	if size >= uintptr(len(record)) {
		return nil, fmt.Errorf("process argument record reached the kernel argument size limit")
	}
	return record[:size], nil
}

func decodeDarwinArgv(record []byte) ([]string, error) {
	const argcSize = 4
	if len(record) < argcSize {
		return nil, errors.New("missing process argument count")
	}
	count := int(int32(binary.NativeEndian.Uint32(record[:argcSize])))
	body := record[argcSize:]
	pathEnd := bytes.IndexByte(body, 0)
	if pathEnd <= 0 {
		return nil, errors.New("missing process executable")
	}
	// Darwin aligns argv after the saved executable path in the LP64 string area.
	// Skip exactly that padding, so an empty argv[0] survives.
	const alignment = 8
	start := (pathEnd + alignment) &^ (alignment - 1)
	if start > len(body) || len(bytes.Trim(body[pathEnd:start], "\x00")) != 0 {
		return nil, errors.New("invalid process argument alignment")
	}
	remaining := body[start:]
	if count < 0 || count > len(remaining) {
		return nil, errors.New("invalid process argument count")
	}
	argv := make([]string, 0, count)
	for range count {
		arg, rest, found := bytes.Cut(remaining, []byte{0})
		if !found {
			return nil, errors.New("incomplete process argument vector")
		}
		if !utf8.Valid(arg) {
			return nil, errors.New("process argument is not valid UTF-8")
		}
		argv = append(argv, string(arg))
		remaining = rest
	}
	return argv, nil
}
