package runner

import (
	"net"
	"os"
	"time"

	"golang.org/x/sys/unix"
)

func waitRunningControlUnreadClose(peer *net.UnixConn, deadline time.Time) error {
	queue, err := unix.Kqueue()
	if err != nil {
		return err
	}
	defer unix.Close(queue)
	raw, err := peer.SyscallConn()
	if err != nil {
		return err
	}
	var registerErr error
	if err := raw.Control(func(fd uintptr) {
		var watch unix.Kevent_t
		// EV_CLEAR lets the wait advance from readable data to EOF without draining the socket.
		unix.SetKevent(&watch, int(fd), unix.EVFILT_READ, unix.EV_ADD|unix.EV_CLEAR)
		_, registerErr = unix.Kevent(queue, []unix.Kevent_t{watch}, nil, nil)
	}); err != nil {
		return err
	}
	if registerErr != nil {
		return registerErr
	}
	var events [1]unix.Kevent_t
	for remaining := time.Until(deadline); remaining > 0; remaining = time.Until(deadline) {
		timeout := unix.NsecToTimespec(remaining.Nanoseconds())
		count, err := unix.Kevent(queue, nil, events[:], &timeout)
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return err
		}
		if count > 0 && events[0].Flags&unix.EV_EOF != 0 {
			return nil
		}
	}
	return os.ErrDeadlineExceeded
}
