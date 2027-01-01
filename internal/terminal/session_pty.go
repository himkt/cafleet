//go:build darwin || linux

package terminal

import (
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"os/exec"
	"runtime"
	"time"

	"golang.org/x/sys/unix"
)

type PTYSession struct {
	master, slave *os.File
	masterFD      int
	started       bool
}

var errPTYDimensions = errors.New("PTY rows and columns must be positive")

func PreparePTY(rows, cols uint16) (*PTYSession, error) {
	if rows == 0 || cols == 0 {
		return nil, errPTYDimensions
	}
	master, slave, fd, err := openNonblockingPTY()
	if err != nil {
		return nil, err
	}
	session := &PTYSession{master: master, slave: slave, masterFD: fd}
	if err := session.resize(rows, cols); err != nil {
		return nil, errors.Join(err, session.Close())
	}
	return session, nil
}

func (session *PTYSession) Start(cmd *exec.Cmd) error {
	if session.slave == nil {
		return os.ErrClosed
	}
	if session.started {
		return errors.New("the PTY already spawned a child")
	}
	if cmd == nil || cmd.Process != nil {
		return errors.New("PTY requires an unstarted command")
	}
	if err := startPTY(cmd, session.slave); err != nil {
		return fmt.Errorf("start PTY child: %w", err)
	}
	session.started = true
	return nil
}

func (session *PTYSession) TryRead(p []byte) (int, error) {
	if session.master == nil {
		return 0, io.EOF
	}
	n, err := readPTYMaster(session.masterFD, p)
	runtime.KeepAlive(session.master)
	return n, err
}

func (session *PTYSession) TryWrite(p []byte) (int, error) {
	if session.master == nil {
		return 0, os.ErrClosed
	}
	n, err := unix.Write(session.masterFD, p)
	runtime.KeepAlive(session.master)
	return max(0, n), err
}

func (session *PTYSession) WaitReadable(deadline time.Time) error {
	return session.waitReady(deadline, unix.POLLIN)
}

func (session *PTYSession) WaitWritable(deadline time.Time) error {
	return session.waitReady(deadline, unix.POLLOUT)
}

func (session *PTYSession) waitReady(deadline time.Time, events int16) error {
	if session.master == nil {
		return os.ErrClosed
	}
	poll := [1]unix.PollFd{{Fd: int32(session.masterFD), Events: events}}
	for {
		remaining := time.Until(deadline)
		if remaining <= 0 {
			return os.ErrDeadlineExceeded
		}
		millis := min((remaining-1)/time.Millisecond+1, math.MaxInt32)
		ready, err := unix.Poll(poll[:], int(millis))
		runtime.KeepAlive(session.master)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return fmt.Errorf("poll PTY master: %w", err)
		}
		if ready == 0 {
			continue
		}
		if !time.Now().Before(deadline) {
			return os.ErrDeadlineExceeded
		}
		observed := poll[0].Revents
		if observed&unix.POLLNVAL != 0 {
			return unix.EBADF
		}
		if observed&(unix.POLLHUP|unix.POLLERR) != 0 {
			if events == unix.POLLIN {
				return nil
			}
			return unix.EPIPE
		}
		if observed&events != 0 {
			return nil
		}
	}
}

func (session *PTYSession) Resize(rows, cols uint16) error {
	if rows == 0 || cols == 0 {
		return errPTYDimensions
	}
	return session.resize(rows, cols)
}

func (session *PTYSession) resize(rows, cols uint16) error {
	if session.master == nil {
		return os.ErrClosed
	}
	err := unix.IoctlSetWinsize(session.masterFD, unix.TIOCSWINSZ, &unix.Winsize{Row: rows, Col: cols})
	runtime.KeepAlive(session.master)
	if err != nil {
		return fmt.Errorf("resize PTY: %w", err)
	}
	return nil
}

func (session *PTYSession) CloseSlave() error {
	if session.slave == nil {
		return nil
	}
	slave := session.slave
	session.slave = nil
	return slave.Close()
}

func (session *PTYSession) Close() error {
	err := session.CloseSlave()
	if session.master == nil {
		return err
	}
	master := session.master
	session.master = nil
	return errors.Join(err, master.Close())
}
