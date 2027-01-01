//go:build darwin || linux

package terminal

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"syscall"

	"github.com/creack/pty"
	"golang.org/x/sys/unix"
)

func openNonblockingPTY() (master, slave *os.File, fd int, err error) {
	master, slave, err = pty.Open()
	if err != nil {
		return nil, nil, 0, fmt.Errorf("open PTY: %w", err)
	}
	fd = int(master.Fd())
	if err := unix.SetNonblock(fd, true); err != nil {
		return nil, nil, 0, fmt.Errorf("set PTY master nonblocking: %w", errors.Join(err, slave.Close(), master.Close()))
	}
	return master, slave, fd, nil
}

func startPTY(cmd *exec.Cmd, slave *os.File) error {
	attrs := syscall.SysProcAttr{}
	if cmd.SysProcAttr != nil {
		attrs = *cmd.SysProcAttr
	}
	attrs.Setsid = true
	attrs.Setctty = true
	attrs.Ctty = 0
	cmd.SysProcAttr = &attrs
	cmd.Stdin = slave
	cmd.Stdout = slave
	cmd.Stderr = slave
	return cmd.Start()
}

func readPTYMaster(fd int, buffer []byte) (int, error) {
	if len(buffer) == 0 {
		return 0, nil
	}
	n, err := unix.Read(fd, buffer)
	if errors.Is(err, unix.EIO) || err == nil && n == 0 {
		return 0, io.EOF
	}
	return max(0, n), err
}
