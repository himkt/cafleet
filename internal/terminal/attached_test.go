//go:build darwin || linux

package terminal

import (
	"errors"
	"io"
	"os"
	"runtime"
	"testing"
	"time"

	"github.com/creack/pty"
	"golang.org/x/sys/unix"
)

func TestAttachedTerminalReadsSizeAndRejectsInvalidGeometry(t *testing.T) {
	master, slave := openAttachedTestPTY(t)
	if !IsTerminal(slave) {
		t.Fatal("private PTY slave is not recognized as a terminal")
	}
	if err := pty.Setsize(master, &pty.Winsize{Rows: 27, Cols: 91}); err != nil {
		t.Fatal(err)
	}
	want := Size{Rows: 27, Cols: 91}
	if got, err := ReadSize(slave); err != nil || got != want {
		t.Fatalf("terminal size = %+v, %v, want %+v", got, err, want)
	}
	attached, err := NewAttachedTerminal(slave)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { closeAttachedTestTerminal(t, attached) })
	if got, err := attached.Size(); err != nil || got != want {
		t.Fatalf("attached terminal size = %+v, %v, want %+v", got, err, want)
	}
	if err := pty.Setsize(master, &pty.Winsize{Rows: 27}); err != nil {
		t.Fatal(err)
	}
	if _, err := attached.Size(); err == nil {
		t.Fatal("accepted zero columns from the terminal")
	}
	file, err := os.CreateTemp(t.TempDir(), "non-terminal-")
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	if IsTerminal(file) {
		t.Fatal("regular file is reported as a terminal")
	}
	if _, err := ReadSize(file); err == nil {
		t.Fatal("regular file returned terminal geometry")
	}
}

func TestAttachedTerminalRestoresRawAttributesAndOriginalFlags(t *testing.T) {
	_, input := openAttachedTestPTY(t)
	_, output := openAttachedTestPTY(t)
	setAttachedTestFlags(t, input, attachedTestFlags(t, input)&^unix.O_NONBLOCK|unix.O_APPEND)
	setAttachedTestFlags(t, output, attachedTestFlags(t, output)&^unix.O_NONBLOCK)
	before := attachedTestAttributes(t, input)
	inputFlags, outputFlags := attachedTestFlags(t, input), attachedTestFlags(t, output)
	attached, err := NewAttachedTerminal(input)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { closeAttachedTestTerminal(t, attached) })
	if _, _, err := attached.Endpoints(); err == nil {
		t.Fatal("endpoints were available before configuration")
	}
	if err := attached.EnterRaw(); err != nil {
		t.Fatal(err)
	}
	if err := attached.EnterRaw(); err == nil {
		t.Fatal("repeated EnterRaw replaced the original attributes")
	}
	assertAttachedTestRaw(t, input)
	if err := attached.ConfigureNonblocking(output); err != nil {
		t.Fatal(err)
	}
	if err := attached.ConfigureNonblocking(output); err == nil {
		t.Fatal("repeated setup replaced saved file status flags")
	}
	if _, _, err := attached.Endpoints(); err != nil {
		t.Fatal(err)
	}
	assertAttachedTestFlags(t, input, inputFlags|unix.O_NONBLOCK)
	assertAttachedTestFlags(t, output, outputFlags|unix.O_NONBLOCK)
	for i := 0; i < 2; i++ {
		if err := attached.Restore(); err != nil {
			t.Fatalf("restore %d: %v", i+1, err)
		}
	}
	if _, _, err := attached.Endpoints(); err == nil {
		t.Fatal("endpoints remained available after restore")
	}
	if got := attachedTestAttributes(t, input); got != before {
		t.Fatalf("terminal attributes after restore = %+v, want %+v", got, before)
	}
	assertAttachedTestFlags(t, input, inputFlags)
	assertAttachedTestFlags(t, output, outputFlags)
}

func TestAttachedTerminalRollsBackLateOutputSetupFailure(t *testing.T) {
	_, input := openAttachedTestPTY(t)
	_, output := openAttachedTestPTY(t)
	before := attachedTestAttributes(t, input)
	inputFlags, outputFlags := attachedTestFlags(t, input), attachedTestFlags(t, output)
	attached, err := NewAttachedTerminal(input)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { closeAttachedTestTerminal(t, attached) })
	if err := attached.EnterRaw(); err != nil {
		t.Fatal(err)
	}
	forced := errors.New("fixture late output setup failure")
	calls := 0
	err = attached.configureWith(output, func(fd int, flags int) error {
		if _, err := unix.FcntlInt(uintptr(fd), unix.F_SETFL, flags); err != nil {
			return err
		}
		calls++
		if calls == 2 {
			assertAttachedTestFlags(t, input, inputFlags|unix.O_NONBLOCK)
			assertAttachedTestFlags(t, output, outputFlags|unix.O_NONBLOCK)
			return forced
		}
		return nil
	})
	if calls != 2 || !errors.Is(err, forced) {
		t.Fatalf("late setup failure = %v after %d changes", err, calls)
	}
	if _, _, err := attached.Endpoints(); err == nil {
		t.Fatal("failed configuration exposed terminal endpoints")
	}
	if got := attachedTestAttributes(t, input); got != before {
		t.Fatalf("late failure left raw mode active: %+v, want %+v", got, before)
	}
	assertAttachedTestFlags(t, input, inputFlags)
	assertAttachedTestFlags(t, output, outputFlags)
}

func TestAttachedTerminalRestoresAliasedStreamsOnUnwind(t *testing.T) {
	master, input := openAttachedTestPTY(t)
	var aliasFD int
	withAttachedTestFD(t, input, func(fd uintptr) error {
		var err error
		aliasFD, err = unix.FcntlInt(fd, unix.F_DUPFD_CLOEXEC, 0)
		return err
	})
	alias := os.NewFile(uintptr(aliasFD), "private terminal alias")
	defer alias.Close()
	if written, err := alias.Write([]byte{'p'}); err != nil || written != 1 {
		t.Fatalf("priming terminal alias: wrote %d bytes, error %v", written, err)
	}
	var primed [1]byte
	if _, err := io.ReadFull(master, primed[:]); err != nil || primed[0] != 'p' {
		t.Fatalf("draining terminal priming byte: got %q, error %v", primed, err)
	}
	before := attachedTestAttributes(t, input)
	flags := attachedTestFlags(t, input)
	forced := errors.New("fixture unwind")
	var recovered any
	func() {
		defer func() { recovered = recover() }()
		attached, err := NewAttachedTerminal(input)
		if err != nil {
			t.Fatal(err)
		}
		defer closeAttachedTestTerminal(t, attached)
		if err := attached.ConfigureNonblocking(alias); err != nil {
			t.Fatal(err)
		}
		if err := attached.EnterRaw(); err != nil {
			t.Fatal(err)
		}
		assertAttachedTestRaw(t, input)
		assertAttachedTestFlags(t, alias, flags|unix.O_NONBLOCK)
		reader, writer, err := attached.Endpoints()
		if err != nil {
			t.Fatal(err)
		}
		assertAttachedTestBytes(t, master, reader, writer)
		panic(forced)
	}()
	if recovered != forced {
		t.Fatalf("unwind value = %v, want original failure", recovered)
	}
	if got := attachedTestAttributes(t, input); got != before {
		t.Fatalf("unwind left attributes %+v, want %+v", got, before)
	}
	assertAttachedTestFlags(t, input, flags)
	assertAttachedTestFlags(t, alias, flags)
}

func assertAttachedTestBytes(t *testing.T, master *os.File, reader io.Reader, writer io.Writer) {
	t.Helper()
	const input = "a\r\x00"
	if _, err := master.Write([]byte(input)); err != nil {
		t.Fatal(err)
	}
	// Closing the private master bounds an incomplete read if the raw-mode path regresses.
	watchdog := time.AfterFunc(time.Second, func() { master.Close() })
	defer watchdog.Stop()
	got := make([]byte, len(input))
	if _, err := io.ReadFull(reader, got); err != nil || string(got) != input {
		t.Fatalf("attached input = %q, %v, want %q", got, err, input)
	}
	const output = "b\n"
	if _, err := writer.Write([]byte(output)); err != nil {
		t.Fatal(err)
	}
	watchdog.Stop()
	var read int
	withAttachedTestFD(t, master, func(fd uintptr) error {
		poll := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
		if _, err := unix.Poll(poll, 1000); err != nil {
			return err
		}
		if poll[0].Revents&unix.POLLIN == 0 {
			return errors.New("private terminal master did not receive output")
		}
		var err error
		read, err = unix.Read(int(fd), got)
		return err
	})
	if string(got[:read]) != output {
		t.Fatalf("attached output = %q, want %q", got[:read], output)
	}
}

func openAttachedTestPTY(t *testing.T) (*os.File, *os.File) {
	t.Helper()
	master, slave, err := pty.Open()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		slave.Close()
		master.Close()
	})
	return master, slave
}

func withAttachedTestFD(t *testing.T, file *os.File, use func(uintptr) error) {
	t.Helper()
	raw, err := file.SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var operationErr error
	if err := raw.Control(func(fd uintptr) { operationErr = use(fd) }); err != nil || operationErr != nil {
		t.Fatalf("native descriptor operation = %v, %v", err, operationErr)
	}
}

func attachedTestFlags(t *testing.T, file *os.File) int {
	t.Helper()
	var flags int
	withAttachedTestFD(t, file, func(fd uintptr) error {
		var err error
		flags, err = unix.FcntlInt(fd, unix.F_GETFL, 0)
		return err
	})
	return flags
}

func setAttachedTestFlags(t *testing.T, file *os.File, flags int) {
	t.Helper()
	withAttachedTestFD(t, file, func(fd uintptr) error {
		_, err := unix.FcntlInt(fd, unix.F_SETFL, flags)
		return err
	})
}

func attachedTestAttributes(t *testing.T, file *os.File) unix.Termios {
	t.Helper()
	const linuxTCGETS, darwinTIOCGETA = 0x5401, 0x40487413
	request := uint(linuxTCGETS)
	if runtime.GOOS == "darwin" {
		request = darwinTIOCGETA
	}
	var termios *unix.Termios
	withAttachedTestFD(t, file, func(fd uintptr) error {
		var err error
		termios, err = unix.IoctlGetTermios(int(fd), request)
		return err
	})
	if runtime.GOOS == "darwin" {
		// Darwin sets PENDIN when restoring canonical input to a terminal.
		termios.Lflag &^= unix.PENDIN
	}
	return *termios
}

func assertAttachedTestRaw(t *testing.T, file *os.File) {
	t.Helper()
	state := attachedTestAttributes(t, file)
	if state.Lflag&(unix.ICANON|unix.ECHO|unix.ISIG) != 0 || state.Oflag&unix.OPOST != 0 {
		t.Fatalf("terminal is not raw: local flags %#x, output flags %#x", state.Lflag, state.Oflag)
	}
}

func assertAttachedTestFlags(t *testing.T, file *os.File, want int) {
	t.Helper()
	if got := attachedTestFlags(t, file); got != want {
		t.Fatalf("file status flags = %#x, want %#x", got, want)
	}
}

func closeAttachedTestTerminal(t *testing.T, attached *AttachedTerminal) {
	t.Helper()
	if err := attached.Close(); err != nil {
		t.Errorf("close attached terminal: %v", err)
	}
}
