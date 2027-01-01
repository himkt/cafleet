package runner

import (
	"fmt"
	"net"
	"os"
	"time"

	"golang.org/x/sys/unix"
)

func waitRunningControlUnreadClose(peer *net.UnixConn, deadline time.Time) error {
	raw, err := peer.SyscallConn()
	if err != nil {
		return err
	}
	var waitErr error
	if err := raw.Control(func(fd uintptr) {
		events := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLRDHUP}}
		for remaining := time.Until(deadline); remaining > 0; remaining = time.Until(deadline) {
			millis := int((remaining + time.Millisecond - 1) / time.Millisecond)
			count, err := unix.Poll(events, millis)
			if err == unix.EINTR {
				continue
			}
			if err != nil {
				waitErr = err
				return
			}
			if count > 0 {
				if events[0].Revents&(unix.POLLRDHUP|unix.POLLHUP) == 0 {
					waitErr = fmt.Errorf("unexpected socket poll events %#x", events[0].Revents)
				}
				return
			}
		}
		waitErr = os.ErrDeadlineExceeded
	}); err != nil {
		return err
	}
	return waitErr
}
