package lookup

import (
	"os"
	"syscall"

	"github.com/himkt/cafleet/internal/host"
	"golang.org/x/sys/unix"
)

func peerPID(fd int) (int, error) {
	return unix.GetsockoptInt(fd, unix.SOL_LOCAL, unix.LOCAL_PEERPID)
}

func acceptPeer(listener int) (int, error) {
	syscall.ForkLock.RLock()
	defer syscall.ForkLock.RUnlock()
	fd, _, err := unix.Accept(listener)
	if err == nil {
		unix.CloseOnExec(fd)
	}
	return fd, err
}

func lookupExecutable(process *host.ProcessInfo) (os.FileInfo, error) {
	return os.Stat(process.Executable)
}
