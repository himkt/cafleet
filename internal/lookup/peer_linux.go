package lookup

import (
	"fmt"
	"os"

	"github.com/himkt/cafleet/internal/host"
	"golang.org/x/sys/unix"
)

func peerPID(fd int) (int, error) {
	credential, err := unix.GetsockoptUcred(fd, unix.SOL_SOCKET, unix.SO_PEERCRED)
	if err != nil {
		return 0, err
	}
	return int(credential.Pid), nil
}

func acceptPeer(listener int) (int, error) {
	fd, _, err := unix.Accept4(listener, unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK)
	return fd, err
}

func lookupExecutable(process *host.ProcessInfo) (os.FileInfo, error) {
	return os.Stat(fmt.Sprintf("/proc/%d/exe", process.Identity.PID))
}
