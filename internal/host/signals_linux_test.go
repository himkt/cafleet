package host

import (
	"context"
	"os"
	"runtime"
	"strconv"
	"syscall"
	"testing"
	"time"
)

func TestDeferredTerminationDeliversPendingThreadSignals(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	observer := buildSignalObserver(t, ctx)
	for _, target := range terminationSignals {
		t.Run(target.name, func(t *testing.T) {
			signal := "CAFLEET_TEST_HOST_THREAD_SIGNAL=" + strconv.Itoa(int(target.number))
			outside := launchSignalTest(t, ctx, observer, "TestHostThreadSignalHelper", signal)
			assertSignalExit(t, outside, target.number, "")
			inside := launchSignalTest(t, ctx, observer, "TestHostThreadSignalHelper", signal, "CAFLEET_TEST_HOST_DEFER_THREAD_SIGNAL=1")
			assertSignalExit(t, inside, target.number, "pending\n")
		})
	}
}

func TestHostThreadSignalHelper(t *testing.T) {
	value := os.Getenv("CAFLEET_TEST_HOST_THREAD_SIGNAL")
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
	send := func() error {
		pid, tid := os.Getpid(), syscall.Gettid()
		_, _, errno := syscall.RawSyscall(syscall.SYS_TGKILL, uintptr(pid), uintptr(tid), uintptr(number))
		if errno != 0 {
			return errno
		}
		return nil
	}
	if os.Getenv("CAFLEET_TEST_HOST_DEFER_THREAD_SIGNAL") == "1" {
		if err := WithDeferredTermination(func() error {
			if err := send(); err != nil {
				return err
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
