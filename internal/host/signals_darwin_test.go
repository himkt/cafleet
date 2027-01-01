//go:build darwin && arm64

package host

import (
	"context"
	"fmt"
	"math"
	"os"
	"runtime"
	"strconv"
	"syscall"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/unix"
)

func TestDarwinDeferredTerminationDeliversPendingThreadSignals(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	observer := buildSignalObserver(t, ctx)
	for _, target := range terminationSignals {
		t.Run(target.name, func(t *testing.T) {
			signal := "CAFLEET_TEST_HOST_DARWIN_THREAD_SIGNAL=" + strconv.Itoa(int(target.number))
			outside := launchSignalTest(t, ctx, observer, "TestDarwinHostThreadSignalHelper", signal)
			assertSignalExit(t, outside, target.number, "")
			inside := launchSignalTest(t, ctx, observer, "TestDarwinHostThreadSignalHelper", signal, "CAFLEET_TEST_HOST_DEFER_THREAD_SIGNAL=1")
			assertSignalExit(t, inside, target.number, "pending\n")
		})
	}
}

func TestDarwinHostThreadSignalHelper(t *testing.T) {
	value := os.Getenv("CAFLEET_TEST_HOST_DARWIN_THREAD_SIGNAL")
	if value == "" {
		return
	}
	number, err := strconv.Atoi(value)
	if err != nil {
		t.Fatal(err)
	}
	switch syscall.Signal(number) {
	case syscall.SIGHUP, syscall.SIGINT, syscall.SIGTERM:
	default:
		t.Fatalf("unexpected probe signal %d", number)
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()

	// Mach leaves carry unchanged. RawSyscall reports x0 in either result slot
	// depending on carry, while thread_self_trap uses x0 for the port or null.
	threadSelfTrap := -27
	port, _, carryResult := syscall.RawSyscall(uintptr(threadSelfTrap), 0, 0, 0)
	if carryResult != 0 {
		port = uintptr(carryResult)
	}
	if port == 0 || port >= math.MaxUint32 {
		t.Fatalf("get current Mach thread port: invalid port %#x", port)
	}
	send := func() error {
		_, _, errno := syscall.RawSyscall(unix.SYS___PTHREAD_KILL, port, uintptr(number), 0)
		if errno != 0 {
			return fmt.Errorf("send signal %d to current Mach thread: %w", number, errno)
		}
		return nil
	}
	if os.Getenv("CAFLEET_TEST_HOST_DEFER_THREAD_SIGNAL") == "1" {
		if err := WithDeferredTermination(func() error {
			if err := send(); err != nil {
				return err
			}
			var pending uint32
			_, _, errno := syscall.RawSyscall(unix.SYS_SIGPENDING, uintptr(unsafe.Pointer(&pending)), 0, 0)
			if errno != 0 {
				return fmt.Errorf("read pending thread signals: %w", errno)
			}
			if pending&(1<<(number-1)) == 0 {
				return fmt.Errorf("signal %d is absent from the calling thread's pending mask %#x", number, pending)
			}
			_, err := os.Stdout.WriteString("pending\n")
			return err
		}); err != nil {
			t.Fatal(err)
		}
	} else if err := send(); err != nil {
		t.Fatal(err)
	}
	t.Fatal("thread-targeted termination signal did not take effect")
}
