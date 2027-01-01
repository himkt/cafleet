//go:build darwin || linux

package host

import (
	"fmt"
	"runtime"
	"syscall"
)

const deferredTerminationMask = 1<<(syscall.SIGHUP-1) | 1<<(syscall.SIGINT-1) | 1<<(syscall.SIGTERM-1)

func WithDeferredTermination(work func() error) error {
	runtime.LockOSThread()
	previous, err := blockTermination()
	if err != nil {
		runtime.UnlockOSThread()
		return fmt.Errorf("block termination signals: %w", err)
	}
	defer func() {
		if err := restoreSignalMask(&previous); err != nil {
			panic(fmt.Errorf("restore thread signal mask: %w", err))
		}
		runtime.UnlockOSThread()
	}()
	return work()
}
