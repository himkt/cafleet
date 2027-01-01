//go:build darwin || linux

package director

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/creack/pty"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/himkt/cafleet/internal/terminal"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

func TestDirectorTransportPrivatePTYAndSIGURGAttachment(t *testing.T) {
	root := attachmentTempRoot(t)
	conn, databasePath := attachmentDatabase(t)
	master, slave, err := pty.Open()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = master.Close(); _ = slave.Close() })
	if err := pty.Setsize(master, &pty.Winsize{Rows: 26, Cols: 180}); err != nil {
		t.Fatal(err)
	}
	relayHostTestControl(t, slave, func(fd uintptr) error {
		return unix.SetNonblock(int(fd), false)
	})
	before := relayHostTestAttributes(t, slave)
	beforeFlags := relayHostTestFlags(t, slave)
	if beforeFlags&unix.O_NONBLOCK != 0 {
		t.Fatalf("private outer PTY must start blocking: flags %#x", beforeFlags)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, sessionTestExecutable(t), "-test.run=^TestDirectorTransportRelayHelper$")
	cmd.Env = append(cmd.Environ(), "CAFLEET_TEST_DIRECTOR_HOST_ROOT="+root, "CAFLEET_TEST_DIRECTOR_HOST_DB="+databasePath)
	cmd.Stdin, cmd.Stdout = slave, slave
	var diagnostics bytes.Buffer
	cmd.Stderr = &diagnostics
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if cmd.ProcessState == nil {
			_ = cmd.Process.Kill()
			_ = cmd.Wait()
		}
	})
	var displayed bytes.Buffer
	relayHostTestReadUntil(t, ctx, master, &displayed, "private-native-ready")
	if got := relayHostTestAttributes(t, slave); got.Lflag&(unix.ICANON|unix.ECHO|unix.ISIG) != 0 {
		t.Fatalf("outer private PTY did not enter raw mode: local flags %#x", got.Lflag)
	}
	if got, want := relayHostTestFlags(t, slave), beforeFlags|unix.O_NONBLOCK; got != want {
		t.Fatalf("outer PTY flags during relay = %#x; want %#x", got, want)
	}
	runner := attachmentProcess(t, cmd.Process.Pid)
	request := func() error {
		requestCtx, end := context.WithTimeout(ctx, 3*time.Second)
		defer end()
		return requestAttachment(requestCtx, root, runner, "codex", conn, func(target host.ProcessIdentity) error {
			if target != runner || target.PID != cmd.Process.Pid {
				return fmt.Errorf("unexpected registration signal target: %+v", target)
			}
			return cmd.Process.Signal(unix.SIGURG)
		})
	}
	if err := request(); err == nil || err.Error() != "fleet create requires an interactive chat editor" {
		t.Fatalf("attachment from a non-editor screen = %v", err)
	}
	attachmentCheckRemoved(t, attachmentDirectory(root, runner))
	relayTestSessionCount(t, conn, "0")
	if _, err := io.WriteString(master, "e"); err != nil {
		t.Fatal(err)
	}
	relayHostTestReadUntil(t, ctx, master, &displayed, "fixture-editor-ready")
	if err := request(); err != nil {
		t.Fatalf("attach after forwarding editor input: %v", err)
	}
	attachmentCheckRemoved(t, attachmentDirectory(root, runner))
	session, fleet, err := ReadSession(conn, runner)
	if err != nil || session == nil || session.Native == nil || session.Native.PID == runner.PID || fleet != nil || session.Agent != "codex" {
		t.Fatalf("successful reply preceded committed unbound session: %+v fleet=%v err=%v", session, fleet, err)
	}
	native, err := host.InspectProcess(session.Native.PID)
	if err != nil || native == nil || native.Zombie || native.Identity != *session.Native || native.ParentPID != runner.PID {
		t.Fatalf("published native process does not match private inner PTY child: %+v, %v", native, err)
	}
	if err := request(); err != nil {
		t.Fatalf("repeat attachment to same registry: %v", err)
	}
	relayTestSessionCount(t, conn, "1")
	if got := sessionTestScalar(t, conn, "SELECT session_id FROM director_sessions"); got != session.ID {
		t.Fatalf("repeat attachment replaced session %q with %q", session.ID, got)
	}
	if _, err := io.WriteString(master, "q"); err != nil {
		t.Fatal(err)
	}
	relayHostTestReadUntil(t, ctx, master, &displayed, "private native tail 日本語")
	err = cmd.Wait()
	var exited *exec.ExitError
	if !errors.As(err, &exited) || exited.ExitCode() != 23 {
		t.Fatalf("transport exit = %v; want native 23; diagnostic %s; output %q", err, &diagnostics, &displayed)
	}
	relayTestSessionCount(t, conn, "0")
	if got := relayHostTestAttributes(t, slave); got != before {
		t.Fatalf("outer PTY attributes after exit = %+v; want %+v", got, before)
	}
	if got := relayHostTestFlags(t, slave); got != beforeFlags {
		t.Fatalf("outer PTY flags after exit = %#x; want %#x", got, beforeFlags)
	}
}

func TestDirectorTransportRelayHelper(t *testing.T) {
	root := os.Getenv("CAFLEET_TEST_DIRECTOR_HOST_ROOT")
	if root == "" {
		return
	}
	ctx, cancel := context.WithTimeout(t.Context(), 13*time.Second)
	defer cancel()
	native := exec.CommandContext(ctx, sessionTestExecutable(t), "-test.run=^TestDirectorTransportNativeHelper$")
	native.Env = append(native.Environ(), "CAFLEET_TEST_DIRECTOR_HOST_INNER=1")
	var conn *sqlite3.Conn
	status, err := RunRelayTransport(ctx, RelayTransportOptions{
		Input: os.Stdin, Output: os.Stdout, Diagnostics: os.Stderr, Native: native, AttachmentRoot: root,
		ResolveAttachment: func(ctx context.Context, child host.ProcessIdentity, argv []string, agent string, expected storage.Identity) (*RelayAttachment, error) {
			if native.Process == nil || child.PID != native.Process.Pid || !slices.Equal(argv, native.Args) || agent != "codex" {
				return nil, errors.New("unexpected native fixture identity or agent")
			}
			if conn == nil {
				var err error
				conn, err = storage.Invocation(os.Getenv("CAFLEET_TEST_DIRECTOR_HOST_DB"), time.Now().Add(2*time.Second))
				if err != nil {
					return nil, err
				}
			}
			identity, err := storage.ReadIdentity(conn)
			if err != nil {
				return nil, err
			}
			if !expected.Same(identity) {
				return nil, errors.New("registration requested another registry")
			}
			return &RelayAttachment{Conn: conn, Database: identity, Agent: agent, Version: "0.177.4", Native: child,
				Server: sessionTestServer(), Context: sessionTestContext()}, nil
		},
	})
	if conn != nil {
		err = errors.Join(err, conn.Close())
	}
	if err != nil {
		t.Fatal(err)
	}
	os.Exit(status)
}

func TestDirectorTransportNativeHelper(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_DIRECTOR_HOST_INNER") != "1" {
		return
	}
	timer := time.AfterFunc(12*time.Second, func() { os.Exit(124) })
	defer timer.Stop()
	attached, err := terminal.NewAttachedTerminal(os.Stdin)
	if err != nil {
		t.Fatal(err)
	}
	if err := attached.EnterRaw(); err != nil {
		t.Fatal(err)
	}
	if _, err := io.WriteString(os.Stdout, "private-native-ready\n"); err != nil {
		t.Fatal(err)
	}
	var input [1]byte
	if _, err := io.ReadFull(os.Stdin, input[:]); err != nil || input[0] != 'e' {
		t.Fatalf("native editor activation input = %q, %v", input, err)
	}
	border := strings.Repeat("─", 180)
	frame := fmt.Sprintf("\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[23;1H%s\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n%s\r\n  GPT-6\x1b[24;3H\x1b]0;fixture-editor-ready\a", border, border)
	if _, err := io.WriteString(os.Stdout, frame); err != nil {
		t.Fatal(err)
	}
	if _, err := io.ReadFull(os.Stdin, input[:]); err != nil || input[0] != 'q' {
		t.Fatalf("native quit input = %q, %v", input, err)
	}
	if _, err := io.WriteString(os.Stdout, "\r\nprivate native tail 日本語\r\n"); err != nil {
		t.Fatal(err)
	}
	if err := attached.Restore(); err != nil {
		t.Fatal(err)
	}
	os.Exit(23)
}

func relayHostTestReadUntil(t *testing.T, ctx context.Context, master *os.File, output *bytes.Buffer, needle string) {
	t.Helper()
	deadline, ok := ctx.Deadline()
	if !ok {
		t.Fatal("private PTY reads require a deadline")
	}
	fd := int(master.Fd())
	var data [8192]byte
	for !bytes.Contains(output.Bytes(), []byte(needle)) {
		if err := ctx.Err(); err != nil || !time.Now().Before(deadline) {
			t.Fatalf("private PTY did not produce %q: %v, output %q", needle, err, output)
		}
		fds := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
		ready, err := unix.Poll(fds, 25)
		if errors.Is(err, unix.EINTR) || err == nil && ready == 0 {
			continue
		}
		if err != nil {
			t.Fatal(err)
		}
		n, err := unix.Read(fd, data[:])
		if n > 0 {
			_, _ = output.Write(data[:n])
		}
		if errors.Is(err, unix.EINTR) || errors.Is(err, unix.EAGAIN) {
			continue
		}
		if err != nil || n == 0 {
			t.Fatalf("private PTY closed before %q: %v, output %q", needle, err, output)
		}
	}
	runtime.KeepAlive(master)
}

func relayHostTestAttributes(t *testing.T, file *os.File) unix.Termios {
	t.Helper()
	const linuxTCGETS, darwinTIOCGETA = 0x5401, 0x40487413
	request := uint(linuxTCGETS)
	if runtime.GOOS == "darwin" {
		request = darwinTIOCGETA
	}
	var attrs *unix.Termios
	relayHostTestControl(t, file, func(fd uintptr) (err error) {
		attrs, err = unix.IoctlGetTermios(int(fd), request)
		return err
	})
	if runtime.GOOS == "darwin" {
		attrs.Lflag &^= unix.PENDIN
	}
	return *attrs
}

func relayHostTestFlags(t *testing.T, file *os.File) int {
	t.Helper()
	var flags int
	relayHostTestControl(t, file, func(fd uintptr) (err error) {
		flags, err = unix.FcntlInt(fd, unix.F_GETFL, 0)
		return err
	})
	if runtime.GOOS == "darwin" {
		// Darwin sets FWASWRITTEN on output independently of mutable status flags.
		const fwaswritten = 0x10000
		flags &^= fwaswritten
	}
	return flags
}

func relayHostTestControl(t *testing.T, file *os.File, inspect func(uintptr) error) {
	t.Helper()
	raw, err := file.SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var inspectErr error
	if err := raw.Control(func(fd uintptr) { inspectErr = inspect(fd) }); err != nil || inspectErr != nil {
		t.Fatalf("inspect outer PTY: %v", errors.Join(err, inspectErr))
	}
}
