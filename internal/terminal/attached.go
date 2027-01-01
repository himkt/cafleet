//go:build darwin || linux

package terminal

import (
	"errors"
	"fmt"
	"io"
	"os"
	"sync"

	"golang.org/x/sys/unix"
)

type Size struct {
	Rows, Cols uint16
}

func IsTerminal(file *os.File) bool {
	return withAttachedFD(file, func(fd uintptr) error {
		_, err := unix.IoctlGetTermios(int(fd), attachedGetAttributes)
		return err
	}) == nil
}

func ReadSize(file *os.File) (Size, error) {
	var size Size
	err := withAttachedFD(file, func(fd uintptr) error {
		var err error
		size, err = readAttachedSize(int(fd))
		return err
	})
	return size, err
}

func readAttachedSize(fd int) (Size, error) {
	size, err := unix.IoctlGetWinsize(fd, unix.TIOCGWINSZ)
	if err != nil {
		return Size{}, fmt.Errorf("reading terminal size: %w", err)
	}
	if size.Row == 0 || size.Col == 0 {
		return Size{}, fmt.Errorf("terminal dimensions must be positive (got %dx%d)", size.Row, size.Col)
	}
	return Size{Rows: size.Row, Cols: size.Col}, nil
}

type AttachedTerminal struct {
	mu           sync.Mutex
	input        *attachedDescriptor
	streams      *attachedStreams
	restore      []func() error
	raw          bool
	restoreAgain bool
}

type attachedDescriptor struct {
	fd int
}

type attachedStreams struct {
	output int
	ready  bool
}

func NewAttachedTerminal(input *os.File) (*AttachedTerminal, error) {
	fd, err := duplicateAttachedFD(input)
	if err != nil {
		return nil, fmt.Errorf("duplicating attached terminal: %w", err)
	}
	return &AttachedTerminal{input: &attachedDescriptor{fd: fd}}, nil
}

func (terminal *AttachedTerminal) Size() (Size, error) {
	terminal.mu.Lock()
	defer terminal.mu.Unlock()
	if terminal.input == nil {
		return Size{}, os.ErrClosed
	}
	return readAttachedSize(terminal.input.fd)
}

func (terminal *AttachedTerminal) EnterRaw() error {
	terminal.mu.Lock()
	defer terminal.mu.Unlock()
	if err := terminal.checkSetup(); err != nil {
		return err
	}
	if terminal.raw {
		return errors.New("attached terminal already entered raw mode")
	}
	fd := terminal.input.fd
	before, err := unix.IoctlGetTermios(fd, attachedGetAttributes)
	if err != nil {
		return errors.Join(fmt.Errorf("reading terminal attributes: %w", err), terminal.restoreLocked())
	}
	attrs := *before
	makeAttachedRaw(&attrs)
	terminal.raw = true
	terminal.restore = append(terminal.restore, func() error {
		if err := unix.IoctlSetTermios(fd, attachedSetAttributes, before); err != nil {
			return fmt.Errorf("terminal restoration requires host recovery: %w", err)
		}
		terminal.raw = false
		return nil
	})
	if err := unix.IoctlSetTermios(fd, attachedSetAttributes, &attrs); err != nil {
		return errors.Join(fmt.Errorf("entering raw terminal mode: %w", err), terminal.restoreLocked())
	}
	return nil
}

func (terminal *AttachedTerminal) ConfigureNonblocking(output *os.File) error {
	return terminal.configureWith(output, setAttachedFlags)
}

func (terminal *AttachedTerminal) configureWith(output *os.File, set func(fd int, flags int) error) error {
	terminal.mu.Lock()
	defer terminal.mu.Unlock()
	if err := terminal.checkSetup(); err != nil {
		return err
	}
	if terminal.streams != nil {
		return errors.New("attached terminal endpoints already configured")
	}
	if err := terminal.configureStreams(output, set); err != nil {
		return errors.Join(err, terminal.restoreLocked())
	}
	return nil
}

func (terminal *AttachedTerminal) configureStreams(output *os.File, set func(fd int, flags int) error) error {
	outputFD, err := duplicateAttachedFD(output)
	if err != nil {
		return fmt.Errorf("duplicating terminal output: %w", err)
	}
	terminal.streams = &attachedStreams{output: outputFD}
	inputFD := terminal.input.fd
	inputFlags, err := unix.FcntlInt(uintptr(inputFD), unix.F_GETFL, 0)
	if err != nil {
		return fmt.Errorf("reading terminal input flags: %w", err)
	}
	outputFlags, err := unix.FcntlInt(uintptr(outputFD), unix.F_GETFL, 0)
	if err != nil {
		return fmt.Errorf("reading terminal output flags: %w", err)
	}
	for _, stream := range []struct {
		name      string
		fd, flags int
	}{
		{"input", inputFD, inputFlags},
		{"output", outputFD, outputFlags},
	} {
		terminal.restore = append(terminal.restore, func() error {
			if err := setAttachedFlags(stream.fd, stream.flags); err != nil {
				return fmt.Errorf("restoring terminal %s flags: %w", stream.name, err)
			}
			return nil
		})
		if err := set(stream.fd, stream.flags|unix.O_NONBLOCK); err != nil {
			return fmt.Errorf("configuring terminal %s: %w", stream.name, err)
		}
	}
	terminal.streams.ready = true
	return nil
}

func (terminal *AttachedTerminal) checkSetup() error {
	if terminal.input == nil {
		return os.ErrClosed
	}
	if terminal.restoreAgain {
		return errors.New("attached terminal requires restoration before setup")
	}
	return nil
}

func (terminal *AttachedTerminal) Endpoints() (io.Reader, io.Writer, error) {
	terminal.mu.Lock()
	defer terminal.mu.Unlock()
	if terminal.streams == nil || !terminal.streams.ready {
		return nil, nil, errors.New("attached terminal endpoints require successful setup")
	}
	input := attachedInput{terminal: terminal, streams: terminal.streams}
	return input, attachedOutput(input), nil
}

func (terminal *AttachedTerminal) Restore() error {
	terminal.mu.Lock()
	defer terminal.mu.Unlock()
	return terminal.restoreLocked()
}

func (terminal *AttachedTerminal) restoreLocked() error {
	if terminal.streams != nil {
		terminal.streams.ready = false
	}
	var result error
	for index := len(terminal.restore) - 1; index >= 0; index-- {
		if err := terminal.restore[index](); err != nil {
			result = errors.Join(result, err)
			continue
		}
		copy(terminal.restore[index:], terminal.restore[index+1:])
		terminal.restore[len(terminal.restore)-1] = nil
		terminal.restore = terminal.restore[:len(terminal.restore)-1]
	}
	terminal.restoreAgain = len(terminal.restore) != 0
	if !terminal.restoreAgain {
		result = errors.Join(result, terminal.closeStreams())
	}
	return result
}

func (terminal *AttachedTerminal) Close() error {
	terminal.mu.Lock()
	defer terminal.mu.Unlock()
	if terminal.input == nil {
		return nil
	}
	err := errors.Join(terminal.restoreLocked(), terminal.closeStreams(), unix.Close(terminal.input.fd))
	terminal.input = nil
	terminal.restore = nil
	return err
}

func (terminal *AttachedTerminal) closeStreams() error {
	if terminal.streams == nil {
		return nil
	}
	err := unix.Close(terminal.streams.output)
	terminal.streams = nil
	return err
}

type attachedInput struct {
	terminal *AttachedTerminal
	streams  *attachedStreams
}

func (input attachedInput) Read(p []byte) (int, error) {
	input.terminal.mu.Lock()
	defer input.terminal.mu.Unlock()
	if !input.streams.ready {
		return 0, os.ErrClosed
	}
	if len(p) == 0 {
		return 0, nil
	}
	for {
		n, err := unix.Read(input.terminal.input.fd, p)
		switch {
		case errors.Is(err, unix.EINTR):
			continue
		case err != nil:
			return 0, err
		case n == 0:
			return 0, io.EOF
		default:
			return n, nil
		}
	}
}

type attachedOutput attachedInput

func (output attachedOutput) Write(p []byte) (int, error) {
	output.terminal.mu.Lock()
	defer output.terminal.mu.Unlock()
	if !output.streams.ready {
		return 0, os.ErrClosed
	}
	if len(p) == 0 {
		return 0, nil
	}
	for {
		n, err := unix.Write(output.streams.output, p)
		switch {
		case errors.Is(err, unix.EINTR):
			continue
		case err != nil:
			return 0, err
		case n != len(p):
			return n, io.ErrShortWrite
		default:
			return n, nil
		}
	}
}

func duplicateAttachedFD(file *os.File) (int, error) {
	var duplicate int
	err := withAttachedFD(file, func(fd uintptr) error {
		var err error
		duplicate, err = unix.FcntlInt(fd, unix.F_DUPFD_CLOEXEC, 0)
		return err
	})
	return duplicate, err
}

func withAttachedFD(file *os.File, use func(uintptr) error) error {
	if file == nil {
		return os.ErrInvalid
	}
	raw, err := file.SyscallConn()
	if err != nil {
		return err
	}
	var operationErr error
	if err := raw.Control(func(fd uintptr) { operationErr = use(fd) }); err != nil {
		return err
	}
	return operationErr
}

func setAttachedFlags(fd, flags int) error {
	_, err := unix.FcntlInt(uintptr(fd), unix.F_SETFL, flags)
	return err
}
