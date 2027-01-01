package host

import (
	"syscall"
	"unsafe"

	"golang.org/x/sys/unix"
)

func blockTermination() (uint32, error) {
	const sigBlock = 1
	blocked := uint32(deferredTerminationMask)
	var previous uint32
	err := threadSignalMask(sigBlock, &blocked, &previous)
	return previous, err
}

func restoreSignalMask(previous *uint32) error {
	const sigSetMask = 3
	return threadSignalMask(sigSetMask, previous, nil)
}

func threadSignalMask(how int, set, previous *uint32) error {
	// Darwin's sigprocmask syscall changes every thread's mask. The pthread
	// syscall changes only the pinned calling thread.
	_, _, errno := syscall.RawSyscall(unix.SYS___PTHREAD_SIGMASK, uintptr(how),
		uintptr(unsafe.Pointer(set)), uintptr(unsafe.Pointer(previous)))
	if errno != 0 {
		return errno
	}
	return nil
}
