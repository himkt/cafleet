//go:build darwin || linux

package host

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"syscall"
	"testing"
	"time"
)

const signalObserverSource = `
#define _POSIX_C_SOURCE 200809L
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    const int watched[] = {SIGHUP, SIGINT, SIGTERM};
    sigset_t mask;
    struct sigaction disposition;
    if (argc < 2 || sigprocmask(SIG_SETMASK, NULL, &mask) != 0) return 100;

    if (strcmp(argv[1], "launch") == 0 && argc >= 3) {
        for (int i = 0; i < 3; i++) {
            if (sigdelset(&mask, watched[i]) != 0 || signal(watched[i], SIG_DFL) == SIG_ERR) return 101;
        }
        if (sigaddset(&mask, SIGUSR1) != 0 || sigprocmask(SIG_SETMASK, &mask, NULL) != 0) return 102;
        execv(argv[2], &argv[2]);
        perror("execv");
        return 103;
    }

    if (strcmp(argv[1], "observe") == 0 && argc == 2) {
        if (sigaction(SIGUSR2, NULL, &disposition) != 0) return 104;
        printf("%d%d%d%d %d\n", sigismember(&mask, SIGHUP), sigismember(&mask, SIGINT),
               sigismember(&mask, SIGTERM), sigismember(&mask, SIGUSR1), disposition.sa_handler == SIG_IGN);
        return 0;
    }

    if (strcmp(argv[1], "deliver") == 0 && argc == 3) {
        int sig = 0;
        if (strcmp(argv[2], "HUP") == 0) sig = SIGHUP;
        if (strcmp(argv[2], "INT") == 0) sig = SIGINT;
        if (strcmp(argv[2], "TERM") == 0) sig = SIGTERM;
        if (sig == 0 || raise(sig) != 0) return 105;
        if (sigpending(&mask) != 0 || sigismember(&mask, sig) != 1) return 106;
        if (write(STDOUT_FILENO, "pending\n", 8) != 8) return 107;
        if (sigemptyset(&mask) != 0 || sigaddset(&mask, sig) != 0 ||
            sigprocmask(SIG_UNBLOCK, &mask, NULL) != 0) return 108;
        return 109;
    }
    return 110;
}
`

func TestDeferredTerminationIsolation(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	observer := buildSignalObserver(t, ctx)
	cmd := launchSignalTest(t, ctx, observer, "TestHostSignalHelper", "CAFLEET_TEST_HOST_SIGNALS=1")
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("signal isolation child: %v\n%s", err, output)
	}
	for _, target := range terminationSignals {
		t.Run(target.name, func(t *testing.T) {
			child := launchSignalTest(t, ctx, observer, "TestHostProcessSignalHelper", "CAFLEET_TEST_HOST_PROCESS_SIGNAL="+target.name)
			assertSignalExit(t, child, target.number, "pending\n")
		})
	}
}

func TestHostProcessSignalHelper(t *testing.T) {
	name := os.Getenv("CAFLEET_TEST_HOST_PROCESS_SIGNAL")
	if name == "" {
		return
	}
	var sig syscall.Signal
	for _, target := range terminationSignals {
		if target.name == name {
			sig = target.number
		}
	}
	if sig == 0 {
		t.Fatalf("unexpected probe signal %q", name)
	}
	signal.Ignore(syscall.SIGUSR2)
	err := WithDeferredTermination(func() error {
		if err := WithDeferredTermination(func() error {
			return syscall.Kill(os.Getpid(), sig)
		}); err != nil {
			return err
		}
		if err := checkSignalObservation(t.Context(), os.Getenv("CAFLEET_HOST_SIGNAL_OBSERVER"), "1111 1\n"); err != nil {
			return err
		}
		_, err := os.Stdout.WriteString("pending\n")
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	// The kernel can deliver the replayed signal to another runtime thread.
	time.Sleep(time.Second)
	t.Fatal("process-directed termination signal did not take effect")
}

func TestHostSignalHelper(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_HOST_SIGNALS") != "1" {
		return
	}
	observer := os.Getenv("CAFLEET_HOST_SIGNAL_OBSERVER")
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	signal.Ignore(syscall.SIGUSR2)
	assertSignalObservation(t, observer, "before scope", "0001 1\n")

	requests := make(chan chan error)
	defer close(requests)
	go func() {
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		for reply := range requests {
			reply <- checkSignalObservation(t.Context(), observer, "0001 1\n")
		}
	}()
	for iteration := 0; iteration < 50; iteration++ {
		err := WithDeferredTermination(func() error {
			reply := make(chan error, 1)
			requests <- reply
			inside := checkSignalObservation(t.Context(), observer, "1111 1\n")
			return errors.Join(inside, <-reply)
		})
		if err != nil {
			t.Fatalf("iteration %d: %v", iteration, err)
		}
		assertSignalObservation(t, observer, fmt.Sprintf("after iteration %d", iteration), "0001 1\n")
	}

	callbackError := errors.New("callback failed")
	if err := WithDeferredTermination(func() error { return callbackError }); !errors.Is(err, callbackError) {
		t.Fatalf("scope error = %v, want %v", err, callbackError)
	}
	assertSignalObservation(t, observer, "after callback error", "0001 1\n")
	func() {
		defer func() {
			if got := recover(); got != callbackError {
				t.Fatalf("recovered %v, want %v", got, callbackError)
			}
		}()
		_ = WithDeferredTermination(func() error { panic(callbackError) })
	}()
	assertSignalObservation(t, observer, "after callback panic", "0001 1\n")

	for _, target := range terminationSignals {
		t.Run(target.name, func(t *testing.T) {
			outside := exec.CommandContext(t.Context(), observer, "deliver", target.name)
			assertSignalExit(t, outside, target.number, "")
			err := WithDeferredTermination(func() error {
				inside := exec.CommandContext(t.Context(), observer, "deliver", target.name)
				assertSignalExit(t, inside, target.number, "pending\n")
				return nil
			})
			if err != nil {
				t.Fatal(err)
			}
		})
	}

	signal.Ignore(syscall.SIGHUP)
	interrupt := make(chan os.Signal, 1)
	signal.Notify(interrupt, syscall.SIGINT)
	defer signal.Stop(interrupt)
	if err := WithDeferredTermination(func() error {
		return syscall.Kill(os.Getpid(), syscall.SIGHUP)
	}); err != nil {
		t.Fatal(err)
	}
	if !signal.Ignored(syscall.SIGHUP) {
		t.Fatal("lost ignored SIGHUP disposition")
	}
	if err := syscall.Kill(os.Getpid(), syscall.SIGINT); err != nil {
		t.Fatal(err)
	}
	select {
	case <-interrupt:
	case <-time.After(time.Second):
		t.Fatal("lost existing SIGINT subscription")
	}
}

var terminationSignals = []struct {
	name   string
	number syscall.Signal
}{
	{"HUP", syscall.SIGHUP},
	{"INT", syscall.SIGINT},
	{"TERM", syscall.SIGTERM},
}

func buildSignalObserver(t *testing.T, ctx context.Context) string {
	t.Helper()
	if path := os.Getenv("CAFLEET_HOST_SIGNAL_OBSERVER"); path != "" {
		if !filepath.IsAbs(path) {
			t.Fatalf("CAFLEET_HOST_SIGNAL_OBSERVER requires an absolute path: %q", path)
		}
		return path
	}
	fixture := t.TempDir()
	source := filepath.Join(fixture, "signal_observer.c")
	if err := os.WriteFile(source, []byte(signalObserverSource), 0o600); err != nil {
		t.Fatal(err)
	}
	observer := filepath.Join(fixture, "signal_observer")
	cmd := exec.CommandContext(ctx, "cc", "-Wall", "-Wextra", "-Werror", "-o", observer, source)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("build native signal observer: %v\n%s", err, output)
	}
	return observer
}

func launchSignalTest(t *testing.T, ctx context.Context, observer, test string, environment ...string) *exec.Cmd {
	t.Helper()
	child := reexecHostTest(t, ctx, test, environment...)
	cmd := exec.CommandContext(ctx, observer, append([]string{"launch"}, child.Args...)...)
	cmd.Env = append(child.Env, "CAFLEET_HOST_SIGNAL_OBSERVER="+observer)
	return cmd
}

func checkSignalObservation(ctx context.Context, observer, want string) error {
	cmd := exec.CommandContext(ctx, observer, "observe")
	got, err := cmd.CombinedOutput()
	if err != nil {
		return fmt.Errorf("observe inherited mask and disposition: %w: %s", err, got)
	}
	if string(got) != want {
		return fmt.Errorf("inherited mask and disposition = %q, want %q", got, want)
	}
	return nil
}

func assertSignalObservation(t *testing.T, observer, label, want string) {
	t.Helper()
	if err := checkSignalObservation(t.Context(), observer, want); err != nil {
		t.Fatalf("%s: %v", label, err)
	}
}

func assertSignalExit(t *testing.T, cmd *exec.Cmd, wantSignal syscall.Signal, wantOutput string) {
	t.Helper()
	output, err := cmd.Output()
	var exit *exec.ExitError
	if !errors.As(err, &exit) {
		t.Fatalf("child exit = %v, want %s; output %q", err, wantSignal, output)
	}
	status, ok := exit.Sys().(syscall.WaitStatus)
	if !ok || !status.Signaled() || status.Signal() != wantSignal || string(output) != wantOutput {
		t.Fatalf("child exit = %v, output %q, stderr %q; want %s, %q", exit, output, exit.Stderr, wantSignal, wantOutput)
	}
}
