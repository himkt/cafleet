package lookup

import (
	"os"

	"github.com/himkt/cafleet/internal/host"
)

func matchingPeer(fd int) *host.ProcessInfo {
	pid, err := peerPID(fd)
	if err != nil {
		return nil
	}
	return matchingProcess(pid)
}

func matchingProcess(pid int) *host.ProcessInfo {
	peer := liveLookupProcess(pid)
	self := liveLookupProcess(os.Getpid())
	if peer == nil || self == nil {
		return nil
	}
	peerExecutable, err := lookupExecutable(peer)
	if err != nil {
		return nil
	}
	selfExecutable, err := lookupExecutable(self)
	if err != nil || !os.SameFile(peerExecutable, selfExecutable) {
		return nil
	}
	confirmed := liveLookupProcess(pid)
	if confirmed == nil || *confirmed != *peer {
		return nil
	}
	return confirmed
}

func liveLookupProcess(pid int) *host.ProcessInfo {
	if pid <= 0 {
		return nil
	}
	process, err := host.InspectProcess(pid)
	if err != nil || process == nil || process.Zombie {
		return nil
	}
	return process
}

func isDescendant(child *host.ProcessInfo, ancestor host.ProcessIdentity) bool {
	for range 64 {
		if child.ParentPID <= 0 || child.ParentPID == child.Identity.PID {
			return false
		}
		parent := liveLookupProcess(child.ParentPID)
		if parent == nil {
			return false
		}
		confirmed := liveLookupProcess(child.Identity.PID)
		if confirmed == nil || *confirmed != *child {
			return false
		}
		if parent.Identity == ancestor {
			return true
		}
		child = parent
	}
	return false
}
