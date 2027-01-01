//go:build darwin || linux

package terminal

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"sync"
	"syscall"
	"time"

	"github.com/creack/pty"
	"golang.org/x/sys/unix"
)

const (
	ptyOutputCapacity = 2 << 20
	ptyReadSize       = 32 << 10
	ptyPollMillis     = 20
	ptyExitDrain      = 100 * time.Millisecond
)

func RunPTY(ctx context.Context, cmd *exec.Cmd, display io.Writer) (int, error) {
	if err := ctx.Err(); err != nil {
		return -1, err
	}
	if cmd.Process != nil {
		return -1, errors.New("PTY requires an unstarted command")
	}
	master, slave, fd, err := openNonblockingPTY()
	if err != nil {
		return -1, err
	}
	defer master.Close()
	if err := startPTY(cmd, slave); err != nil {
		return -1, fmt.Errorf("start PTY child: %w", errors.Join(err, slave.Close()))
	}

	childDone := make(chan struct{})
	var waitErr error
	go func() {
		waitErr = cmd.Wait()
		close(childDone)
	}()

	output := newPTYOutput()
	stopCancellation := context.AfterFunc(ctx, func() { output.abort(ctx.Err()) })
	defer stopCancellation()
	displayDone := make(chan struct{})
	go func() {
		defer close(displayDone)
		output.writeTo(display)
	}()

	// Darwin can discard unread output when the last slave closes on child exit.
	err = drainPTY(ctx, fd, childDone, output)
	err = errors.Join(err, slave.Close())
	if err == nil {
		output.finish()
		select {
		case <-displayDone:
			err = output.failure()
		case <-ctx.Done():
			err = ctx.Err()
		}
	}
	if err == nil {
		select {
		case <-childDone:
		case <-ctx.Done():
		}
	}
	err = errors.Join(err, ctx.Err())
	if err != nil {
		output.abort(err)
		if killErr := cmd.Process.Kill(); killErr != nil && !errors.Is(killErr, os.ErrProcessDone) {
			err = errors.Join(err, fmt.Errorf("kill PTY child: %w", killErr))
		}
	}
	<-childDone
	var exitErr *exec.ExitError
	if waitErr != nil && !errors.As(waitErr, &exitErr) {
		err = errors.Join(err, waitErr)
	}
	if cmd.ProcessState == nil {
		return -1, err
	}
	return cmd.ProcessState.ExitCode(), err
}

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

func drainPTY(ctx context.Context, fd int, childDone <-chan struct{}, output *ptyOutput) error {
	var deadline time.Time
	var buf [ptyReadSize]byte
	poll := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		if err := output.failure(); err != nil {
			return err
		}
		if deadline.IsZero() {
			select {
			case <-childDone:
				deadline = time.Now().Add(ptyExitDrain)
			default:
			}
		} else if !time.Now().Before(deadline) {
			return nil
		}
		ready, err := unix.Poll(poll, ptyPollMillis)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return fmt.Errorf("poll PTY master: %w", err)
		}
		if ready == 0 {
			if !deadline.IsZero() {
				return nil
			}
			continue
		}
		n, err := readPTYMaster(fd, buf[:])
		switch {
		case errors.Is(err, unix.EINTR), errors.Is(err, unix.EAGAIN):
			continue
		case errors.Is(err, io.EOF):
			return nil
		case err != nil:
			return fmt.Errorf("read PTY master: %w", err)
		}
		beforeQueue := time.Now()
		if err := output.enqueue(buf[:n]); err != nil {
			return err
		}
		if !deadline.IsZero() {
			// Backpressure must leave time to read the child's remaining kernel-buffered bytes.
			deadline = deadline.Add(time.Since(beforeQueue))
		}
	}
}

type ptyOutput struct {
	changed  *sync.Cond
	buf      []byte
	start    int
	size     int
	finished bool
	err      error
}

func newPTYOutput() *ptyOutput {
	return &ptyOutput{changed: sync.NewCond(&sync.Mutex{}), buf: make([]byte, ptyOutputCapacity)}
}

func (q *ptyOutput) enqueue(data []byte) error {
	q.changed.L.Lock()
	defer q.changed.L.Unlock()
	for q.err == nil && len(data) > len(q.buf)-q.size {
		q.changed.Wait()
	}
	if q.err != nil {
		return q.err
	}
	end := (q.start + q.size) % len(q.buf)
	first := copy(q.buf[end:], data)
	copy(q.buf[:], data[first:])
	q.size += len(data)
	q.changed.Signal()
	return nil
}

func (q *ptyOutput) dequeue(data []byte) int {
	q.changed.L.Lock()
	defer q.changed.L.Unlock()
	for q.err == nil && q.size == 0 && !q.finished {
		q.changed.Wait()
	}
	if q.err != nil || q.size == 0 {
		return 0
	}
	n := min(len(data), q.size)
	first := copy(data[:n], q.buf[q.start:])
	copy(data[first:n], q.buf[:])
	q.start = (q.start + n) % len(q.buf)
	q.size -= n
	q.changed.Signal()
	return n
}

func (q *ptyOutput) writeTo(display io.Writer) {
	var buf [ptyReadSize]byte
	for {
		n := q.dequeue(buf[:])
		if n == 0 {
			return
		}
		written, err := display.Write(buf[:n])
		if err == nil && written != n {
			err = io.ErrShortWrite
		}
		if err != nil {
			q.abort(fmt.Errorf("write PTY display: %w", err))
			return
		}
	}
}

func (q *ptyOutput) finish() {
	q.changed.L.Lock()
	defer q.changed.L.Unlock()
	q.finished = true
	q.changed.Broadcast()
}

func (q *ptyOutput) abort(err error) {
	q.changed.L.Lock()
	defer q.changed.L.Unlock()
	if q.err == nil {
		q.err = err
		q.buf = nil
	}
	q.changed.Broadcast()
}

func (q *ptyOutput) failure() error {
	q.changed.L.Lock()
	defer q.changed.L.Unlock()
	return q.err
}
