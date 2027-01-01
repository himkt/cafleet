package host

import (
	"encoding/binary"
	"errors"
	"fmt"
	"time"
	"unsafe"

	"golang.org/x/sys/unix"
)

func processGroupPIDs(group int) ([]int, error) {
	const query = "kern.proc.pgrp"
	const attempts = 3
	for range attempts {
		records, err := unix.SysctlRaw(query, group)
		if errors.Is(err, unix.ENOMEM) {
			continue
		}
		if err != nil {
			return nil, fmt.Errorf("read process group %d: %w", group, err)
		}
		if len(records)%unix.SizeofKinfoProc != 0 {
			return nil, fmt.Errorf("%s returned a partial kinfo_proc record", query)
		}
		var layout unix.KinfoProc
		const pidOffset = unsafe.Offsetof(layout.Proc) + unsafe.Offsetof(layout.Proc.P_pid)
		pids := make([]int, 0, len(records)/unix.SizeofKinfoProc)
		for len(records) > 0 {
			pid := int(int32(binary.NativeEndian.Uint32(records[pidOffset : pidOffset+4])))
			if err := validatePID(pid); err != nil {
				return nil, err
			}
			pids = append(pids, pid)
			records = records[unix.SizeofKinfoProc:]
		}
		return pids, nil
	}
	return nil, fmt.Errorf("%s kept growing during the read", query)
}

func signalDescendant(identity ProcessIdentity, group int, signal unix.Signal, deadline time.Time) error {
	return signalDescendantPID(identity, group, signal, deadline)
}
