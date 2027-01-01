//go:build darwin || linux

package host

import (
	"fmt"
	"os"
	"os/signal"
	"runtime"
	"sync"
	"syscall"
)

const deferredTerminationMask = 1<<(syscall.SIGHUP-1) | 1<<(syscall.SIGINT-1) | 1<<(syscall.SIGTERM-1)

var processTermination struct {
	sync.Mutex
	active  int
	pending chan os.Signal
}

func WithDeferredTermination(work func() error) error {
	runtime.LockOSThread()
	previous, err := blockTermination()
	if err != nil {
		runtime.UnlockOSThread()
		return fmt.Errorf("block termination signals: %w", err)
	}
	// Children inherit the pinned thread's mask, but the kernel may deliver
	// process-directed signals to any other Go runtime thread.
	deferProcessTermination()
	defer func() {
		pending := stopDeferringProcessTermination()
		if err := restoreSignalMask(&previous); err != nil {
			panic(fmt.Errorf("restore thread signal mask: %w", err))
		}
		if pending != nil {
			if err := syscall.Kill(os.Getpid(), pending.(syscall.Signal)); err != nil {
				panic(fmt.Errorf("redeliver %s: %w", pending, err))
			}
		}
		runtime.UnlockOSThread()
	}()
	return work()
}

func deferProcessTermination() {
	processTermination.Lock()
	defer processTermination.Unlock()
	if processTermination.active == 0 {
		// The first pending signal terminates the CLI when the last scope exits.
		processTermination.pending = make(chan os.Signal, 1)
		for _, sig := range [...]syscall.Signal{syscall.SIGHUP, syscall.SIGINT, syscall.SIGTERM} {
			if !signal.Ignored(sig) {
				signal.Notify(processTermination.pending, sig)
			}
		}
	}
	processTermination.active++
}

func stopDeferringProcessTermination() os.Signal {
	processTermination.Lock()
	defer processTermination.Unlock()
	if processTermination.active == 0 {
		panic("termination scope underflow")
	}
	processTermination.active--
	if processTermination.active != 0 {
		return nil
	}
	pending := processTermination.pending
	processTermination.pending = nil
	signal.Stop(pending)
	select {
	case sig := <-pending:
		return sig
	default:
		return nil
	}
}
